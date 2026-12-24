using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Linq;
using System.Threading.Tasks;
using Godot;
using MegaCrit.Sts2.Core.Combat;
using MegaCrit.Sts2.Core.Commands;
using MegaCrit.Sts2.Core.Context;
using MegaCrit.Sts2.Core.DevConsole;
using MegaCrit.Sts2.Core.Entities.Multiplayer;
using MegaCrit.Sts2.Core.Entities.Players;
using MegaCrit.Sts2.Core.GameActions;
using MegaCrit.Sts2.Core.GameActions.Multiplayer;
using MegaCrit.Sts2.Core.Multiplayer.Replay;
using MegaCrit.Sts2.Core.Multiplayer.Serialization;
using MegaCrit.Sts2.Core.Nodes.Audio;
using MegaCrit.Sts2.Core.Nodes.Combat;
using MegaCrit.Sts2.Core.Nodes.Screens.Overlays;
using MegaCrit.Sts2.Core.Runs;
using MegaCrit.Sts2.Core.Saves;
using MegaCrit.Sts2.Core.Settings;
using SpireLens.Core.Replay.Playback;

namespace SpireLens.Core;

public enum CombatRewindKind
{
    /// <summary>Take back the last thing the player did.</summary>
    Undo,

    /// <summary>Go back to the start of the current turn.</summary>
    Turn,
}

/// <summary>Whether a rewind can run now, and what it does (<see cref="Note"/>) or why not.</summary>
public readonly record struct CombatRewindAvailability(bool InCombat, string? BlockedReason, string? Note, int Turn = 0)
{
    public bool CanRewind => BlockedReason == null;
}

/// <summary>
/// Undo and restart-turn for the fight in progress.
///
/// The game cannot restore a combat, and its state is spread over private
/// fields of a couple of hundred card, relic, power and monster classes, so
/// putting a live fight back in place would fail silently wherever one was
/// missed. Instead the fight is restarted (<see cref="RoomResetter"/>, same
/// RNG) and the player's own inputs are fed back in up to the wanted point,
/// behind a black cover, muted, with the game's waits turned off. The game
/// simulates every step, so SpireLens's stats rebuild themselves along with it.
///
/// The inputs come from the game's in-memory log of the current combat
/// (<c>CombatReplayWriter._replay</c>), which a Core hot reload does not lose.
/// That log also holds the full state after every action. The replay is
/// compared against it, so a rewind that did not reproduce the fight is
/// reported rather than passed off as exact.
/// </summary>
public static class CombatRewinder
{
    /// <summary>From the request until the fight is shown again; game input is swallowed meanwhile.</summary>
    public static bool IsRunning { get; private set; }

    public static CombatRewindAvailability Describe(CombatRewindKind kind)
    {
        try
        {
            if (CombatManager.Instance?.IsInProgress != true) return Blocked(false, "not in combat");
            if (IsRunning) return Blocked(true, "already rewinding");

            var room = RoomResetter.Describe();
            if (!room.CanRestart) return Blocked(true, room.BlockedReason!);
            // The save under an event's fight replays the event, not the fight.
            if (room.RoomNoun != "combat") return Blocked(true, "not in a fight an event started");

            var inputs = ReadInputs(out var blocked);
            if (inputs == null) return Blocked(true, blocked!);
            var kinds = inputs.Select(i => i.Kind).ToList();

            if (kind == CombatRewindKind.Undo)
            {
                int keep = CombatRewindPlan.UndoKeepCount(kinds);
                return keep < 0
                    ? Blocked(true, "nothing to undo yet")
                    : new CombatRewindAvailability(true, null, DescribeUndo(inputs[keep]));
            }

            int turn = LocalPlayer()?.PlayerCombatState?.TurnNumber ?? 0;
            if (turn <= 0) return Blocked(true, "no turn in progress");
            return CombatRewindPlan.ActedThisTurn(kinds)
                ? new CombatRewindAvailability(true, null, "takes back everything you did this turn", turn)
                : Blocked(true, "nothing done this turn yet");
        }
        catch (Exception e)
        {
            CoreMain.Logger.Error($"CombatRewinder: availability check failed: {e}");
            return Blocked(CombatManager.Instance?.IsInProgress == true, "unavailable");
        }
    }

    /// <summary>Fire-and-forget. False, with the fight untouched, when it cannot run.</summary>
    public static bool Request(CombatRewindKind kind, string source)
    {
        var availability = Describe(kind);
        if (!availability.CanRewind)
        {
            CoreMain.Logger.Info($"CombatRewinder: {kind} refused ({availability.BlockedReason}, source={source})");
            return false;
        }

        // Copied now: the restart throws this combat's log away.
        var inputs = ReadInputs(out _)!;
        var expected = CurrentLog()!.checksumData.ToList();
        int keep = kind == CombatRewindKind.Undo
            ? CombatRewindPlan.UndoKeepCount(inputs.Select(i => i.Kind).ToList())
            : inputs.Count;
        int? stopAtTurn = kind == CombatRewindKind.Turn ? availability.Turn : null;

        IsRunning = true;
        var session = new Session(kind, inputs.Take(keep).ToList(), stopAtTurn, expected);
        if (RoomResetter.RequestRewind(session, source)) return true;
        IsRunning = false;
        return false;
    }

    private static CombatRewindAvailability Blocked(bool inCombat, string reason) => new(inCombat, reason, null);

    private static string DescribeUndo(Input input) => input.Kind switch
    {
        CombatInputKind.PlayCard => $"takes back {CardName(input)}",
        CombatInputKind.UsePotion => "takes back the potion you used",
        CombatInputKind.DiscardPotion => "takes back the potion you discarded",
        CombatInputKind.EndTurn => "goes back to before you ended your turn",
        _ => "goes back to your last card choice",
    };

    private static string CardName(Input input)
    {
        try
        {
            if (input.Event.action is NetPlayCardAction play && play.card.ToCardModelOrNull() is { } card)
                return card.Title;
        }
        catch { }
        return "the last card you played";
    }

    private static Player? LocalPlayer()
    {
        var state = RunManager.Instance?.State;
        return state == null ? null : LocalContext.GetMe(state) ?? state.Players.FirstOrDefault();
    }

    // -------- The game's log of this combat --------

    internal readonly record struct Input(CombatInputKind Kind, CombatReplayEvent Event);

    private static CombatReplay? CurrentLog() => RunManager.Instance?.CombatReplayWriter?._replay;

    /// <summary>
    /// The player's inputs since the fight began. Hook actions, action resumes
    /// and the end-of-turn handshake are left out: the game produces those
    /// itself while the inputs are replayed.
    /// </summary>
    private static List<Input>? ReadInputs(out string? blocked)
    {
        blocked = null;
        var log = CurrentLog();
        if (log == null)
        {
            blocked = "the game kept no log of this fight";
            return null;
        }

        var inputs = new List<Input>();
        foreach (var e in log.events)
        {
            if (e.eventType == CombatReplayEventType.PlayerChoice)
            {
                inputs.Add(new Input(CombatInputKind.Choice, e));
                continue;
            }
            if (e.eventType != CombatReplayEventType.GameAction) continue;
            switch (e.action)
            {
                case NetPlayCardAction: inputs.Add(new Input(CombatInputKind.PlayCard, e)); break;
                case NetUsePotionAction: inputs.Add(new Input(CombatInputKind.UsePotion, e)); break;
                case NetDiscardPotionGameAction: inputs.Add(new Input(CombatInputKind.DiscardPotion, e)); break;
                case NetEndPlayerTurnAction: inputs.Add(new Input(CombatInputKind.EndTurn, e)); break;
                case NetConsoleCmdGameAction:
                    blocked = "a console command was used in this fight";
                    return null;
            }
        }
        return inputs;
    }

    internal enum Outcome
    {
        /// <summary>The player has a fight they can carry on with.</summary>
        Playable,

        /// <summary>The game wants a choice nobody made; only a clean restart is honest.</summary>
        NeedsCleanRestart,
    }

    /// <summary>
    /// One rewind. <see cref="RoomResetter"/> calls <see cref="Begin"/> once the
    /// screen is black, <see cref="ReplayAsync"/> once the fight is loaded, and
    /// <see cref="End"/> whatever happened.
    /// </summary>
    internal sealed class Session(
        CombatRewindKind kind,
        List<Input> inputs,
        int? stopAtTurn,
        List<ReplayChecksumData> expected)
    {
        // Above every game screen and the SpireLens menu.
        private const int CoverLayer = 1100;
        private const double ReplayTimeScale = 8;
        private const double RevealSeconds = 0.15;
        private const int SettleFrames = 3;
        private const int UnaskedChoiceFrames = 10;
        private static readonly TimeSpan StallLimit = TimeSpan.FromSeconds(10);

        private CanvasLayer? _cover;
        private ColorRect? _coverRect;
        private FastModeType? _fastMode;
        private ReplayCardSelector? _selector;
        private IDisposable? _selectorScope;
        private string? _problem;

        public string Describe() => $"{kind}, {inputs.Count} input(s)" + (stopAtTurn is { } t ? $", up to turn {t}" : "");

        /// <summary>Cover, mute and speed the game up. The screen is already faded out.</summary>
        public void Begin()
        {
            if (Engine.GetMainLoop() is SceneTree tree)
            {
                _cover = new CanvasLayer { Name = "SpireLensRewindCover", Layer = CoverLayer };
                _coverRect = new ColorRect { Color = Colors.Black, MouseFilter = Control.MouseFilterEnum.Stop };
                _coverRect.SetAnchorsAndOffsetsPreset(Control.LayoutPreset.FullRect);
                _cover.AddChild(_coverRect);
                tree.Root.AddChild(_cover);
            }
            var prefs = SaveManager.Instance.PrefsSave;
            _fastMode = prefs.FastMode;
            prefs.FastMode = FastModeType.Instant;
            Engine.TimeScale = ReplayTimeScale;
            NAudioManager.Instance?.SetMasterVol(0f);
        }

        public async Task<Outcome> ReplayAsync()
        {
            var tree = (SceneTree)Engine.GetMainLoop();
            var total = Stopwatch.StartNew();
            var stalled = Stopwatch.StartNew();
            int next = 0, readyFrames = 0;
            string notReady = "";

            if (HasChoiceFrom(0))
            {
                _selector = new ReplayCardSelector();
                _selectorScope = ReplayPlayer.PushLocalSelector(_selector);
            }

            while (true)
            {
                await tree.ToSignal(tree, SceneTree.SignalName.ProcessFrame);
                // The game's hit-stop effect resets the time scale to 1.
                Engine.TimeScale = ReplayTimeScale;

                // Without a selector the game opens its own screen, which is
                // what a choice being given back to the player needs.
                if (_selector is { Pending: null } && !HasChoiceFrom(next)) DropSelector();

                if (stalled.Elapsed > StallLimit)
                {
                    _problem = $"stuck before input {next + 1}/{inputs.Count}: {notReady}";
                    break;
                }

                var player = LocalPlayer();
                if (player == null) { _problem = "the run went away"; break; }

                if (_selector?.Pending is { } pending)
                {
                    readyFrames = 0;
                    if (next >= inputs.Count || inputs[next].Kind != CombatInputKind.Choice
                        || !TryAnswer(player, pending, inputs[next].Event))
                    {
                        _problem = $"the game asked for a choice that was not made at input {next + 1}/{inputs.Count}";
                        LogResult(total, next);
                        return Outcome.NeedsCleanRestart;
                    }
                    next++;
                    stalled.Restart();
                    continue;
                }

                if (!ReadyForInput(player, out bool choiceOpen, out notReady))
                {
                    readyFrames = 0;
                    if (choiceOpen && _selector == null && next >= inputs.Count) break;
                    continue;
                }

                readyFrames++;
                bool done = stopAtTurn is { } turn
                    ? player.PlayerCombatState!.TurnNumber >= turn
                    : next >= inputs.Count;
                if (done)
                {
                    if (readyFrames < SettleFrames) continue;
                    break;
                }
                if (next >= inputs.Count) continue;

                var input = inputs[next];
                if (input.Kind == CombatInputKind.Choice)
                {
                    // Not asked for this time; the state comparison says whether it mattered.
                    if (readyFrames < UnaskedChoiceFrames) continue;
                    CoreMain.Logger.Warn($"CombatRewinder: recorded choice at input {next + 1} was not asked for");
                }
                else
                {
                    Feed(player, input);
                }
                next++;
                readyFrames = 0;
                stalled.Restart();
            }

            LogResult(total, next);
            return Outcome.Playable;
        }

        /// <summary>Give the game back. Safe to call without <see cref="Begin"/>.</summary>
        public void End()
        {
            Quietly(DropSelector);
            if (_fastMode is { } fastMode)
            {
                Quietly(() => SaveManager.Instance.PrefsSave.FastMode = fastMode);
                Quietly(() => Engine.TimeScale = 1);
                Quietly(() => NAudioManager.Instance?.SetMasterVol(SaveManager.Instance.SettingsSave.VolumeMaster));
                _fastMode = null;
            }
            Quietly(Reveal);
            IsRunning = false;
            if (_problem == null) return;
            _problem = null;
            Quietly(() => HotReloadToast.Show((SceneTree)Engine.GetMainLoop(), "SpireLens: that rewind was not exact (see log)"));
        }

        private void Reveal()
        {
            var cover = _cover;
            _cover = null;
            if (cover == null || !GodotObject.IsInstanceValid(cover)) return;
            var tween = cover.CreateTween();
            tween.TweenProperty(_coverRect, "color:a", 0f, RevealSeconds);
            tween.TweenCallback(Callable.From(cover.QueueFree));
        }

        private bool HasChoiceFrom(int index)
        {
            for (int i = index; i < inputs.Count; i++)
                if (inputs[i].Kind == CombatInputKind.Choice) return true;
            return false;
        }

        private void DropSelector()
        {
            var scope = _selectorScope;
            _selectorScope = null;
            _selector = null;
            scope?.Dispose();
        }

        private static bool ReadyForInput(Player player, out bool choiceOpen, out string why)
        {
            choiceOpen = false;
            var hand = NPlayerHand.Instance;
            if (CombatManager.Instance.IsInProgress)
                choiceOpen = NOverlayStack.Instance?.Peek() != null
                    || (hand != null && hand.CurrentMode != NPlayerHand.Mode.Play);
            if (!ReplayInputFeeder.CombatReadyForInput(out why)) return false;
            why = choiceOpen ? "a choice is open" : "the turn is not ready for input";
            return !choiceOpen
                && player.PlayerCombatState?.Phase == PlayerTurnPhase.Play
                && !CombatManager.Instance.IsPlayerReadyToEndTurn(player)
                && RunManager.Instance.ActionQueueSynchronizer.CombatState == ActionSynchronizerCombatState.PlayPhase;
        }

        private static void Feed(Player player, Input input)
        {
            switch (input.Event.action)
            {
                // A card can end the turn by itself, and then the player's own
                // end turn must not end the next one too.
                case NetEndPlayerTurnAction end when end.turnNumber != player.PlayerCombatState!.TurnNumber:
                    return;
                // Marks the potion as queued, which its slot shows.
                case NetUsePotionAction use when player.GetPotionAtSlotIndex((int)use.potionIndex) is { } potion:
                    var target = use.targetId.HasValue
                        ? CombatManager.Instance.DebugOnlyGetState()?.GetCreature(use.targetId)
                        : use.targetPlayerId.HasValue ? player.Creature : null;
                    potion.EnqueueManualUse(target);
                    return;
                // The exact action the player queued. One the game cancelled
                // the first time (its target already dead) cancels again.
                case { } action:
                    RunManager.Instance.ActionQueueSynchronizer.RequestEnqueue(action.ToGameAction(player));
                    return;
            }
        }

        private bool TryAnswer(Player player, ReplayCardSelector.Request pending, CombatReplayEvent recorded)
        {
            if (recorded.playerChoiceResult is not { } net) return false;
            var run = RunManager.Instance;
            var result = PlayerChoiceResult.FromNetData(player, run.State!, net);
            var picked = ReplayInputFeeder.MapToOptions(result, pending.Options);
            if (picked == null) return false;

            // With a selector installed the game does not announce the choice,
            // so it would be missing from the new log (breaking the next undo)
            // and from the run recording. Announce it as its screen would have,
            // under the id the game just reserved.
            var choices = run.PlayerChoiceSynchronizer;
            uint reserved = choices.ChoiceIds[run.State!.GetPlayerSlotIndex(player)];
            choices.SyncLocalChoice(player, reserved - 1, result);
            _selector!.Complete(picked);
            return true;
        }

        private void LogResult(Stopwatch total, int fed)
        {
            _problem ??= FirstDifference();
            string summary = $"CombatRewinder: {kind} replayed {fed}/{inputs.Count} input(s) in {total.ElapsedMilliseconds}ms";
            if (_problem == null) CoreMain.Logger.Info($"{summary}; state matches the original fight");
            else CoreMain.Logger.Warn($"{summary}; not exact: {_problem}");
        }

        /// <summary>
        /// Compare the state after every step with the original fight's. Ids of
        /// actions, hooks and choices are left out: they count from the start
        /// of the session, so a restarted fight always numbers them differently.
        /// </summary>
        private string? FirstDifference()
        {
            var replayed = CurrentLog()?.checksumData;
            if (replayed == null) return "the replayed fight has no log to compare";
            for (int i = 0; i < Math.Min(replayed.Count, expected.Count); i++)
            {
                if (!StateBytes(replayed[i].fullState).AsSpan().SequenceEqual(StateBytes(expected[i].fullState)))
                    return $"state {i + 1} differs (was '{expected[i].context}', now '{replayed[i].context}')";
            }
            return null;
        }

        private static byte[] StateBytes(NetFullCombatState state)
        {
            var writer = new PacketWriter { WarnOnGrow = false };
            writer.WriteList(state.Creatures);
            writer.WriteList(state.Players);
            writer.Write(state.Rng);
            return writer.Buffer.AsSpan(0, writer.BytePosition).ToArray();
        }

        private static void Quietly(Action body)
        {
            try { body(); }
            catch (Exception e) { CoreMain.Logger.Error($"CombatRewinder: cleanup step failed: {e}"); }
        }
    }
}
