using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Linq;
using System.Reflection;
using Godot;
using MegaCrit.Sts2.Core.Combat;
using MegaCrit.Sts2.Core.Context;
using MegaCrit.Sts2.Core.Entities.Actions;
using MegaCrit.Sts2.Core.Entities.Multiplayer;
using MegaCrit.Sts2.Core.Entities.Players;
using MegaCrit.Sts2.Core.GameActions;
using MegaCrit.Sts2.Core.GameActions.Multiplayer;
using MegaCrit.Sts2.Core.Models;
using MegaCrit.Sts2.Core.Multiplayer.Replay;
using MegaCrit.Sts2.Core.Multiplayer.Serialization;
using MegaCrit.Sts2.Core.Nodes.Combat;
using MegaCrit.Sts2.Core.Nodes.Rooms;
using MegaCrit.Sts2.Core.Nodes.Screens.Overlays;
using MegaCrit.Sts2.Core.Rooms;
using MegaCrit.Sts2.Core.Runs;
using MegaCrit.Sts2.Core.Saves;
using SpireLens.Core.Replay;
using SpireLens.Core.Replay.Playback;

namespace SpireLens.Core;

public enum CombatUndoKind
{
    /// <summary>Take back the last thing the player did.</summary>
    LastAction,

    /// <summary>Go back to the start of the current turn.</summary>
    Turn,
}

/// <summary>Whether an undo can run now, and what it does (<see cref="Note"/>) or why not.</summary>
public readonly record struct CombatUndoAvailability(bool InCombat, string? BlockedReason, string? Note, int Turn = 0)
{
    public bool CanUndo => BlockedReason == null;
}

/// <summary>
/// Undo and restart turn: puts the live fight back where it was, in place.
///
/// Just before each card, potion or end turn the player makes takes effect, the
/// contents of every object that makes up the fight are remembered
/// (<see cref="ObjectGraphSnapshot"/>), along with SpireLens's own stats, so
/// both always tell the same story. Undoing writes them back into the same
/// objects and redraws the screen from them (<see cref="CombatView"/>).
///
/// It works across a turn's end because the game's turn loop waits for the
/// player at one and the same place every turn, holding nothing about which
/// turn it is: it carries on from whatever turn the state says.
///
/// The state is compared with what the game itself reported at the remembered
/// moment, and a difference is logged and shown.
/// </summary>
public static class CombatUndo
{
    /// <summary>Keeps memory bounded in very long fights; the oldest steps go first.</summary>
    private const int MaxRememberedObjects = 1_500_000;

    private sealed record Step(
        GameAction Action,
        string Note,
        int Turn,
        ObjectGraphSnapshot State,
        CombatView.Look Look,
        byte[] Fingerprint,
        int UnresolvedActions,
        ReplayRecorder.RewindMark? RecordingMark);

    private static readonly List<Step> Steps = new();
    private static CombatTurnState? _combat;
    private static ActionExecutor? _executor;
    private static bool _hooked;
    private static bool _failed;

    // What this game version lacks that undo needs. Undo stays off when set.
    private static string? _missing;

    // How long each save of the current fight took, in ms.
    private static readonly List<double> SaveTimes = new();

    private static readonly ObjectGraphSnapshot.Taker Taker = new(new ObjectGraphSnapshot.Policy(
        IsOpaque,
        value => value is AbstractModel { IsMutable: false },
        value => value is GodotObject,
        value => GodotObject.IsInstanceValid((GodotObject)value)));

    // -------- Lifecycle --------

    public static void InitializeHooks()
    {
        var missing = CombatView.MissingMembers().Concat(MissingNamespaces()).ToList();
        if (missing.Count > 0)
        {
            _missing = string.Join(", ", missing);
            CoreMain.Logger.Error("CombatUndo: undo is OFF. This game version no longer has: " + _missing
                + ". Find what replaced each; see \"After every game update\" in docs/surviving-sts2-updates.md.");
            return;
        }
        RunManager.Instance.RunStarted += OnRunStarted;
        CombatManager.Instance.CombatSetUp += OnCombatSetUp;
        CombatManager.Instance.CombatEnded += OnCombatEnded;
        _hooked = true;
        Attach();
    }

    public static void Shutdown()
    {
        if (_hooked)
        {
            RunManager.Instance.RunStarted -= OnRunStarted;
            CombatManager.Instance.CombatSetUp -= OnCombatSetUp;
            CombatManager.Instance.CombatEnded -= OnCombatEnded;
            _hooked = false;
        }
        Detach();
        Forget();
    }

    private static void OnRunStarted(RunState _)
    {
        Forget();
        Attach();
    }

    private static void OnCombatEnded(CombatRoom _) => Forget();

    /// <summary>
    /// Save the fight once while it is still loading, and throw the result
    /// away. The first save compiles the code and works out each type's
    /// fields, which would otherwise hold up the player's first card.
    /// </summary>
    private static void OnCombatSetUp(CombatState _)
    {
        try
        {
            if (ReplayPlaybackGuard.SuppressTracking || !RunManager.Instance.IsSingleplayerOrFakeMultiplayer) return;
            if (CombatManager.Instance._turnState is not { } combat || RunManager.Instance.State is not { } run) return;
            var timer = Stopwatch.StartNew();
            TakeSnapshot(run, combat);
            Fingerprint(run);
            CoreMain.Logger.Info($"CombatUndo: warmed up in {timer.Elapsed.TotalMilliseconds:F1}ms");
        }
        catch (Exception e)
        {
            // Only costs the head start; the real saves report their own failures.
            CoreMain.Logger.Warn($"CombatUndo: warm-up failed: {e}");
        }
    }

    private static ObjectGraphSnapshot TakeSnapshot(RunState run, CombatTurnState combat)
    {
        lock (RunTracker.SnapshotLock) return Taker.Take(Roots(run, combat), RunTracker.SnapshotStatics);
    }

    // The game makes a new executor for every run.
    private static void Attach()
    {
        Detach();
        _executor = RunManager.Instance.ActionExecutor;
        if (_executor != null) _executor.BeforeActionExecuted += OnBeforeAction;
    }

    private static void Detach()
    {
        if (_executor != null) _executor.BeforeActionExecuted -= OnBeforeAction;
        _executor = null;
    }

    private static void Forget()
    {
        LogSaveTimes();
        Steps.Clear();
        _combat = null;
        _failed = false;
    }

    private static void LogSaveTimes()
    {
        if (SaveTimes.Count == 0) return;
        var sorted = SaveTimes.Order().ToList();
        CoreMain.Logger.Info($"CombatUndo: {sorted.Count} saves this fight, typical {sorted[sorted.Count / 2]:F1}ms, "
            + $"worst {sorted[^1]:F1}ms, first {SaveTimes[0]:F1}ms");
        SaveTimes.Clear();
    }

    // -------- Remembering --------

    private static void OnBeforeAction(GameAction action)
    {
        try
        {
            if (action is not (PlayCardAction or UsePotionAction or DiscardPotionGameAction or EndPlayerTurnAction)) return;
            if (ReplayPlaybackGuard.SuppressTracking) return;
            var combat = CombatManager.Instance._turnState;
            if (combat is not { IsInProgress: true } || !RunManager.Instance.IsSingleplayerOrFakeMultiplayer) return;
            if (!ReferenceEquals(combat, _combat))
            {
                Forget();
                _combat = combat;
            }
            if (_failed) return;

            var run = RunManager.Instance.State!;
            var player = LocalPlayer(run)!;
            var timer = Stopwatch.StartNew();
            // Before the snapshot, which must not count this action as resolved.
            var mark = ReplayRecorder.MarkForRewind(action);
            var state = TakeSnapshot(run, combat);
            Steps.Add(new Step(
                action, Describe(action, player), player.PlayerCombatState!.TurnNumber, state,
                CombatView.Capture(combat.State), Fingerprint(run), UnresolvedInputs(), mark));
            Trim();

            SaveTimes.Add(timer.Elapsed.TotalMilliseconds);
            CoreMain.LogDebug($"CombatUndo: remembered {state.ObjectCount} objects in {SaveTimes[^1]:F1}ms");
        }
        catch (Exception e)
        {
            // A gap would make undo skip an action without saying so.
            Steps.Clear();
            _failed = true;
            CoreMain.Logger.Error($"CombatUndo: could not remember the fight, undo is off until the next one: {e}");
        }
    }

    private static IEnumerable<object?> Roots(RunState run, CombatTurnState combat) =>
    [
        run,
        combat,
        CombatManager.Instance.History,
        CombatManager.Instance._cardOrPotionEffectDepth,
        RunManager.Instance.CombatReplayWriter?._replay,
        EncounterTurnDamage.SnapshotRoot(run),
        Patches.RelicBarFilterPatch.ResolvedCombatRelics,
    ];

    private static void Trim()
    {
        long total = Steps.Sum(s => (long)s.State.ObjectCount);
        // The first step of the current turn stays: restart turn needs it.
        while (total > MaxRememberedObjects && Steps.Count > 1 && Steps[0].Turn != Steps[^1].Turn)
        {
            total -= Steps[0].State.ObjectCount;
            Steps.RemoveAt(0);
        }
    }

    /// <summary>
    /// The fight's own data, whichever mod it comes from, is walked. The engine,
    /// the game's services, and data that never changes once made are not.
    /// </summary>
    private static bool IsOpaque(Type type)
    {
        if (type.IsArray) return false;
        if (typeof(GodotObject).IsAssignableFrom(type)) return true;
        string ns = type.Namespace ?? "";
        if (ns == "System" || ns.StartsWith("System.", StringComparison.Ordinal))
            return !(ns.StartsWith("System.Collections", StringComparison.Ordinal)
                || type == typeof(Random)
                || type.FullName!.StartsWith("System.Tuple`", StringComparison.Ordinal)
                || type.IsValueType);
        if (OpaqueNamespaces.Any(o => ns == o || ns.StartsWith(o + ".", StringComparison.Ordinal))) return true;
        return type == typeof(CombatManager) || type == typeof(CombatStateTracker) || type == typeof(RunManager)
            || type == typeof(NetFullCombatState) || typeof(SerializableRun).IsAssignableFrom(type);
    }

    private static readonly string[] OpaqueNamespaces =
    [
        "Godot", "HarmonyLib", "Microsoft",
        "MegaCrit.Sts2.Core.Nodes",
        "MegaCrit.Sts2.Core.GameActions",
        "MegaCrit.Sts2.Core.Localization",
        "MegaCrit.Sts2.Core.Logging",
        "MegaCrit.Sts2.Core.Platform",
        "MegaCrit.Sts2.Core.Assets",
        "MegaCrit.Sts2.Core.Bindings",
        "MegaCrit.Sts2.Core.Multiplayer.Game",
        "MegaCrit.Sts2.Core.Multiplayer.Transport",
    ];

    /// <summary>A renamed namespace would quietly pull the game's services into the snapshot.</summary>
    private static IEnumerable<string> MissingNamespaces()
    {
        var present = typeof(CombatManager).Assembly.GetTypes().Select(t => t.Namespace ?? "").ToHashSet();
        return OpaqueNamespaces
            .Where(ns => ns.StartsWith("MegaCrit.", StringComparison.Ordinal))
            .Where(ns => !present.Any(p => p == ns || p.StartsWith(ns + ".", StringComparison.Ordinal)))
            .Select(ns => ns + ".*");
    }

    // -------- Undoing --------

    public static CombatUndoAvailability Describe(CombatUndoKind kind)
    {
        bool inCombat = false;
        try
        {
            inCombat = CombatManager.Instance?.IsInProgress == true;
            if (_missing != null) return Blocked(inCombat, "off: SpireLens needs an update for this game version");
            if (!inCombat) return Blocked(false, "not in combat");
            if (ReplayPlaybackGuard.SuppressTracking) return Blocked(true, "a replay is playing");
            if (!RunManager.Instance.IsSingleplayerOrFakeMultiplayer) return Blocked(true, "singleplayer only");
            if (_failed) return Blocked(true, "could not keep track of this fight, see log");

            int index = FindStep(kind, out int turn);
            if (index < 0)
                return Blocked(true, kind == CombatUndoKind.Turn ? "nothing done this turn yet" : "nothing to undo yet");
            if (!ReadyToUndo()) return Blocked(true, "wait for your turn and for cards to finish");
            return new CombatUndoAvailability(true, null,
                kind == CombatUndoKind.Turn ? "takes back everything you did this turn" : Steps[index].Note, turn);
        }
        catch (Exception e)
        {
            CoreMain.Logger.Error($"CombatUndo: availability check failed: {e}");
            return Blocked(inCombat, "unavailable");
        }
    }

    /// <summary>Put the fight back. False, with the fight untouched, when it cannot be done now.</summary>
    public static bool Run(CombatUndoKind kind, string source)
    {
        var availability = Describe(kind);
        if (!availability.CanUndo)
        {
            CoreMain.Logger.Info($"CombatUndo: {kind} refused ({availability.BlockedReason}, source={source})");
            return false;
        }

        var timer = Stopwatch.StartNew();
        int index = FindStep(kind, out _);
        var step = Steps[index];
        Steps.RemoveRange(index, Steps.Count - index);
        var run = RunManager.Instance.State!;
        string? problem = null;
        try
        {
            CombatView.Detach(step.Look);
            lock (RunTracker.SnapshotLock) step.State.Restore();
            AfterRestore(run, step);
            if (!Fingerprint(run).AsSpan().SequenceEqual(step.Fingerprint))
                problem = "the restored state differs from the original";
        }
        catch (Exception e)
        {
            problem = "restoring failed";
            CoreMain.Logger.Error($"CombatUndo: {e}");
        }

        // Whatever happened, the screen has to show the state there is now.
        problem = CombatView.Rebuild(step.Look, _combat!.State, LocalPlayer(run)!) ?? problem;
        if (step.RecordingMark is { } mark) ReplayRecorder.RecordRewind(mark, kind.ToString());

        string summary = $"CombatUndo: {kind} back to before '{step.Action.GetType().Name}' on turn {step.Turn} "
            + $"in {timer.ElapsedMilliseconds}ms (source={source})";
        if (problem == null)
        {
            CoreMain.Logger.Info(summary);
            return true;
        }
        CoreMain.Logger.Warn($"{summary}; not exact: {problem}");
        if (Engine.GetMainLoop() is SceneTree tree)
            HotReloadToast.Show(tree, "SpireLens: that undo was not exact (see log)");
        return true;
    }

    /// <summary>
    /// The action was already queued when its step was taken. Undone means
    /// never asked for, so what queueing alone had changed goes too.
    /// </summary>
    private static void AfterRestore(RunState run, Step step)
    {
        foreach (var player in run.Players)
            foreach (var potion in player.Potions) potion.IsQueued = false;

        var events = RunManager.Instance.CombatReplayWriter?._replay?.events;
        if (events == null) return;
        int left = step.UnresolvedActions;
        for (int i = events.Count - 1; i >= 0 && left > 0; i--)
        {
            if (!IsPlayerInput(events[i])) continue;
            events.RemoveAt(i);
            left--;
        }
    }

    /// <summary>Queued inputs of the player's that have not started, the one about to start included.</summary>
    private static int UnresolvedInputs()
    {
        int queued = RunManager.Instance.ActionQueueSet._actionQueues
            .SelectMany(q => q.actions)
            .Count(a => a.State == GameActionState.WaitingForExecution
                && a is PlayCardAction or UsePotionAction or DiscardPotionGameAction or EndPlayerTurnAction);
        return Math.Max(1, queued);
    }

    private static bool IsPlayerInput(CombatReplayEvent e) =>
        e.eventType == CombatReplayEventType.GameAction
        && e.action is NetPlayCardAction or NetUsePotionAction or NetDiscardPotionGameAction or NetEndPlayerTurnAction;

    private static int FindStep(CombatUndoKind kind, out int turn)
    {
        turn = 0;
        var combat = CombatManager.Instance._turnState;
        if (combat == null || !ReferenceEquals(combat, _combat)) return -1;
        // A play the game cancelled as it started changed nothing.
        while (Steps.Count > 0 && Steps[^1].Action.State == GameActionState.Canceled) Steps.RemoveAt(Steps.Count - 1);

        int current = turn = LocalPlayer(RunManager.Instance.State!)?.PlayerCombatState?.TurnNumber ?? 0;
        return kind == CombatUndoKind.LastAction
            ? Steps.Count - 1
            : Steps.FindIndex(s => s.Turn == current);
    }

    private static bool ReadyToUndo()
    {
        var player = LocalPlayer(RunManager.Instance.State!);
        return ReplayInputFeeder.CombatReadyForInput(out _)
            && NCombatRoom.Instance != null
            && NOverlayStack.Instance?.Peek() == null
            && player?.PlayerCombatState?.Phase == PlayerTurnPhase.Play
            && !CombatManager.Instance.IsPlayerReadyToEndTurn(player)
            && RunManager.Instance.ActionQueueSynchronizer.CombatState == ActionSynchronizerCombatState.PlayPhase;
    }

    private static CombatUndoAvailability Blocked(bool inCombat, string reason) => new(inCombat, reason, null);

    private static Player? LocalPlayer(RunState run) => LocalContext.GetMe(run) ?? run.Players.FirstOrDefault();

    private static string Describe(GameAction action, Player player)
    {
        try
        {
            switch (action)
            {
                case PlayCardAction play when play.NetCombatCard.ToCardModelOrNull() is { } card:
                    return $"takes back {card.Title}";
                case UsePotionAction use when player.GetPotionAtSlotIndex((int)use.PotionIndex) is { } potion:
                    return $"takes back {potion.Title.GetFormattedText()}";
                case DiscardPotionGameAction:
                    return "takes back the potion you discarded";
                case EndPlayerTurnAction:
                    return "goes back to before you ended your turn";
            }
        }
        catch (Exception e)
        {
            CoreMain.LogDebug($"CombatUndo: could not name the action: {e.Message}");
        }
        return "takes back your last action";
    }

    /// <summary>The game's own full account of the fight, less the ids that only ever count up.</summary>
    private static byte[] Fingerprint(RunState run)
    {
        var state = NetFullCombatState.FromRun(run, null);
        var writer = new PacketWriter { WarnOnGrow = false };
        writer.WriteList(state.Creatures);
        writer.WriteList(state.Players);
        writer.Write(state.Rng);
        return writer.Buffer.AsSpan(0, writer.BytePosition).ToArray();
    }
}
