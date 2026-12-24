using System;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Threading.Tasks;
using MegaCrit.Sts2.Core.Combat;
using MegaCrit.Sts2.Core.Helpers;
using MegaCrit.Sts2.Core.Models;
using MegaCrit.Sts2.Core.Multiplayer;
using MegaCrit.Sts2.Core.Multiplayer.Game;
using MegaCrit.Sts2.Core.Nodes;
using MegaCrit.Sts2.Core.Nodes.Audio;
using MegaCrit.Sts2.Core.Rooms;
using MegaCrit.Sts2.Core.Runs;
using MegaCrit.Sts2.Core.Saves;
using MegaCrit.Sts2.Core.Saves.Validation;

namespace SpireLens.Core;

/// <summary>
/// What a restart would replay right now. Either <see cref="RoomNoun"/> names
/// what a restart would replay ("combat", "shop", "rest site"), or
/// <see cref="BlockedReason"/> says why nothing can be.
///
/// <see cref="ReplayNote"/> describes where the replay actually lands, because
/// that differs by room. Replaying a fight already won returns you to its
/// reward screen rather than to the top of the fight — a real destination, and
/// often the wanted one, so it is offered and described honestly rather than
/// refused for not being the start of the room.
/// </summary>
public readonly record struct RoomRestartAvailability(
    string? RoomNoun,
    string? BlockedReason,
    string? ReplayNote = null,
    RestartKind Kind = RestartKind.Room)
{
    public bool CanRestart => BlockedReason == null;
    public bool UndoesDeath => Kind == RestartKind.UndoDeath;
}

/// <summary>
/// What dying destroys, kept so the death can be undone. Written by
/// <see cref="RoomResetter.CaptureDeathRestorePoint"/> immediately before the
/// game processes a loss.
/// </summary>
public sealed class DeathRestorePoint
{
    public int ProfileId { get; set; }

    /// <summary>The game's run identity, <c>SerializableRun.StartTime</c>, which also names its <c>{StartTime}.run</c> history entry.</summary>
    public long GameStartTime { get; set; }

    /// <summary>The SpireLens run record whose room-entry snapshot rewinds with the game.</summary>
    public string RunId { get; set; } = "";

    /// <summary><c>current_run.save</c> as it stood when the player died, in the game's own JSON.</summary>
    public string RunSave { get; set; } = "";

    /// <summary>The progress save as it stood just before the loss was recorded into it.</summary>
    public string Progress { get; set; } = "";

    public string RoomNoun { get; set; } = "room";
    public string ReplayNote { get; set; } = "";
}

/// <summary>
/// The room-entry state a pre-finished-room save overwrites, kept so a won
/// fight can be fought again and an Ancient's bonus can be picked again.
/// Written by <see cref="RoomResetter.OnRunSaveWriting"/> at that save,
/// immediately before the game replaces the room-entry run save with the
/// room's aftermath.
/// </summary>
public sealed class RoomEntryRestorePoint
{
    public int ProfileId { get; set; }

    /// <summary>The game's run identity, <c>SerializableRun.StartTime</c>.</summary>
    public long GameStartTime { get; set; }

    /// <summary>The SpireLens run record the kept room-entry snapshot belongs to.</summary>
    public string RunId { get; set; } = "";

    /// <summary><c>current_run.save</c> as it stood at room entry, in the game's own JSON.</summary>
    public string RunSave { get; set; } = "";

    /// <summary>
    /// The progress state as it stood before a win was counted into it. Null
    /// for an Ancient, whose choice counts nothing that a replay would repeat.
    /// </summary>
    public string? Progress { get; set; }

    /// <summary>The run record as it stood at room entry, in the on-disk shape.</summary>
    public string RecordSnapshot { get; set; } = "";

    /// <summary>The save point <see cref="RecordSnapshot"/> describes (<c>RunTracker.DescribeRunSavePoint</c>).</summary>
    public string RecordSavePoint { get; set; } = "";

    /// <summary>
    /// The save point of the save that replaced the room-entry one: the
    /// victory save, or the finished Ancient's. The point is only valid while
    /// the run-save snapshot still names it: any later save means the game has
    /// moved on.
    /// </summary>
    public string SupersedingSavePoint { get; set; } = "";

    /// <summary>
    /// "combat"; "event" when an event option started the fight and the
    /// room-entry save replays the event; or
    /// <see cref="RoomResetter.AncientBonus"/>.
    /// </summary>
    public string RoomNoun { get; set; } = "combat";
}

/// <summary>
/// Which kind of restart to run. <see cref="Room"/> replays the run save on
/// disk; <see cref="UndoDeath"/> and <see cref="RoomEntry"/> replay a save
/// SpireLens kept from before the game deleted or overwrote it. A refight and
/// a re-picked Ancient bonus are both <see cref="RoomEntry"/>.
/// </summary>
public enum RestartKind
{
    Room,
    UndoDeath,
    RoomEntry,
}

/// <summary>
/// Restarts the room the player is currently in, from the state it began with.
///
/// This needs no snapshot of its own. Slay the Spire 2's run save is already a
/// room-boundary snapshot: <c>RunManager.EnterMapPointInternal</c> writes
/// <c>SaveRun(null)</c> on map-node entry — before the room type is even rolled —
/// and nothing is written while the player is inside a fight, a shop, or an
/// event. So for the duration of a room, <c>current_run.save</c> on disk IS that
/// room's opening state, RNG included; restarting is just replaying the save the
/// game already wrote. Because the RNG is restored too, the re-rolled room is
/// the same room, with the same encounter, the same merchant stock, or the same
/// event.
///
/// The two exceptions are the only places the game rewrites the save with a
/// pre-finished room: <c>CombatManager</c> at combat victory, and
/// <c>EventRoom.OnEventStateChanged</c> when an Ancient event finishes. Past
/// either point the save is the room's aftermath rather than its opening. A
/// replay of a won fight lands on its reward screen, which is worth going back
/// to, so <see cref="Describe"/> offers it and says so. A replay of a finished
/// Ancient lands after the choice with nothing left to do, so there the
/// restart replays the room-entry save <see cref="OnRunSaveWriting"/> kept.
///
/// The load sequence mirrors the main menu's Continue button
/// (<c>NMainMenu</c>: FromSerializable → SetUpSavedSingleplayer → LoadRun),
/// with <c>RunManager.CleanUp()</c> inserted first because
/// <c>SetUpSavedSingleplayer</c> throws when <c>RunManager.State</c> is non-null.
/// <c>CleanUp</c> is the same teardown Save and Quit / Abandon use: it sets
/// <c>ShouldSave = false</c> (so the abandoned attempt can never overwrite the
/// save), calls <c>CombatManager.Reset(graceful)</c>, and nulls <c>State</c>.
/// It deliberately does NOT call <c>RunManager.OnEnded</c>, so no run outcome is
/// stamped and no <c>RunEnded</c> fires.
///
/// The run record rewinds with the game. A restarted <i>combat</i> would be fine
/// on its own — this is the Continue path, so <c>RunStarted</c> re-fires with
/// the same <c>_startTime</c>, <c>RunTracker.OnRunStarted</c> adopts the
/// existing record, and the adopt already discards <c>_pendingCombat</c>, so the
/// abandoned fight is never promoted. Shops and events get no such protection:
/// gold spent, cards bought, relics taken and HP traded are committed as they
/// happen, so replaying the room without rewinding the record would bank them
/// twice — in the exact stats the room exists to produce, per-relic attribution
/// included. <c>RunTracker.RollBackToLastRunSave</c> restores the snapshot taken
/// as the game wrote the save on disk — at map-node entry, and again whenever
/// the game rewrites it with a pre-finished room (after the won fight is
/// promoted, or once the Ancient's choice has landed) — so the record rewinds to
/// exactly the point the game replays. A main-menu Continue rewinds to the same
/// snapshot. It is mirrored to disk, so a hot reload mid-room keeps it; when
/// none exists <see cref="Describe"/> refuses — refusing beats quietly
/// inflating or erasing part of the run.
///
/// Death is the one room ending that destroys the save a restart replays:
/// <c>RunManager.OnEnded</c> deletes <c>current_run.save</c> on a loss. It also
/// records the loss everywhere the game keeps score — <c>progress.save</c>
/// (losses, the win streak reset, playtime, per-card and per-encounter losses,
/// and the score the game-over screen banks) and a <c>{StartTime}.run</c>
/// history entry — and SpireLens stamps its record <c>outcome=loss</c>.
/// <see cref="CaptureDeathRestorePoint"/> runs just before all of that and
/// keeps the run save and the untouched progress, so undoing a death replays
/// the room and reverses every one of those records instead of leaving behind
/// a loss that never happened. The only things it cannot reverse are the ones
/// that already left the machine: the game's run metrics upload, and any Steam
/// achievement unlocked on the way out.
/// </summary>
public static class RoomResetter
{
    // The game's own transitions default to 0.8s each, which is right for a
    // deliberate main-menu Continue and far too slow for a retry the player
    // wants to feel instant. These are not zero because the run scene is torn
    // down and rebuilt in between: an uncovered swap shows a frame or two of
    // half-destroyed scene. Short enough to read as a blink, long enough to
    // hide the rebuild.
    private const float FadeOutSeconds = 0.12f;
    private const float FadeInSeconds = 0.18f;

    private static bool _restartInProgress;

    /// <summary>
    /// Whether a restart can run right now and what it would replay. Read on
    /// every menu open, so the row explains itself rather than silently doing
    /// nothing.
    /// </summary>
    public static RoomRestartAvailability Describe()
    {
        try
        {
            if (_restartInProgress) return Blocked("already restarting");
            if (Replay.Playback.ReplayPlaybackGuard.SuppressTracking) return Blocked("a replay is playing");

            var run = RunManager.Instance;

            // Dead, whether still on the game-over screen or already back on
            // the main menu: all that is left to replay is what was kept
            // before the game deleted the save.
            if (run == null || !run.IsInProgress || run.IsGameOver)
            {
                var death = FindDeathRestorePoint(run, out var deathBlocked);
                return death == null
                    ? Blocked(deathBlocked)
                    : new RoomRestartAvailability(death.RoomNoun, null, death.ReplayNote, RestartKind.UndoDeath);
            }

            if (run.IsCleaningUp) return Blocked("run is shutting down");

            // SetUpSavedSingleplayer is singleplayer-only; the multiplayer
            // equivalent needs a LoadRunLobby we have no way to rebuild here.
            if (run.NetService == null || run.NetService.Type != NetGameType.Singleplayer)
                return Blocked("singleplayer only");

            if (SaveManager.Instance?.HasRunSave != true) return Blocked("no run save on disk");

            // Without a rewind snapshot the run record cannot rewind with the
            // game, and a shop or event would bank what it did here twice.
            if (!RunTracker.HasRunSaveSnapshot) return Blocked("no run-save snapshot");

            var state = run.State;

            // The base of the room stack, not the top: an event that started a
            // fight has the combat room on top, but the save replays the map
            // point, so what actually comes back is the event.
            var room = state?.BaseRoom;
            if (state == null || room == null) return Blocked("between rooms");

            bool combatRunning = CombatManager.Instance?.IsInProgress == true;

            switch (room)
            {
                case CombatRoom:
                    // Victory rewrites the save with the room marked
                    // pre-finished, so replaying lands on the reward screen
                    // rather than at the top of the fight. That is a place
                    // worth going back to, so offer it and say where it goes.
                    return combatRunning
                        ? Available("combat", FromTheStart)
                        : Available("combat rewards", ToTheRewardScreen);

                case MerchantRoom:
                    // Merchants never save. The whole visit is replayable.
                    return Available("shop", FromTheStart);

                // Rest sites and treasure rooms write no save either, exactly
                // like merchants, so the same replay works for them.
                case RestSiteRoom:
                    return Available("rest site", FromTheStart);

                case TreasureRoom:
                    return Available("treasure room", FromTheStart);

                case EventRoom eventRoom:
                    // Ancient events are the one event kind that saves on
                    // completion (EventRoom.OnEventStateChanged), so once the
                    // bonus is picked the save on disk only replays to just
                    // after the pick. The choice itself comes back from the
                    // room-entry save kept at that moment; without one (picked
                    // before this build was running) there is nothing to redo.
                    if (eventRoom.IsPreFinished)
                    {
                        return FindRoomEntryPoint(run)?.RoomNoun == AncientBonus
                            ? new RoomRestartAvailability(AncientBonus, null, RepickTheBonus, RestartKind.RoomEntry)
                            : Blocked("nothing kept from before the ancient bonus was picked");
                    }

                    // An event option that started a fight leaves that fight's
                    // victory save behind, which replays the reward screen
                    // rather than the event.
                    if (FoughtAtCurrentMapPoint(state) && !combatRunning)
                        return Available("event rewards", ToTheRewardScreen);

                    return Available(
                        eventRoom.CanonicalEvent is AncientEventModel ? AncientBonus : "event",
                        FromTheStart);

                default:
                    // Every room type the game has is handled above, so this is
                    // the map itself, where there is no room to replay.
                    return Blocked("no room to restart");
            }
        }
        catch (Exception e)
        {
            CoreMain.Logger.Error($"RoomResetter: availability check failed: {e}");
            return Blocked("unavailable");
        }
    }

    public static bool CanRestart => Describe().CanRestart;

    /// <summary>
    /// Fire-and-forget entry point. Returns false without touching the live run
    /// if a restart is not currently possible.
    /// </summary>
    public static bool Request(string source)
    {
        var availability = Describe();
        if (!availability.CanRestart)
        {
            CoreMain.Logger.Info(
                $"RoomResetter: restart refused ({availability.BlockedReason}, source={source})");
            return false;
        }

        _restartInProgress = true;
        TaskHelper.RunSafely(RestartAsync(
            availability.RoomNoun!,
            availability.Kind,
            source));
        return true;
    }

    /// <summary>
    /// Restart the fight in progress and replay <paramref name="rewind"/>'s
    /// inputs before showing it again (<see cref="CombatRewinder"/>).
    /// </summary>
    internal static bool RequestRewind(CombatRewinder.Session rewind, string source)
    {
        var availability = Describe();
        if (availability is not { CanRestart: true, Kind: RestartKind.Room, RoomNoun: "combat" })
        {
            CoreMain.Logger.Info(
                $"RoomResetter: rewind refused ({availability.BlockedReason ?? availability.RoomNoun}, source={source})");
            return false;
        }

        _restartInProgress = true;
        TaskHelper.RunSafely(RestartAsync("combat", RestartKind.Room, source, rewind));
        return true;
    }

    /// <summary>
    /// Whether the fight just won can be fought again, and what that replays.
    ///
    /// <see cref="Describe"/> can only replay the save on disk, and a victory
    /// overwrites the room-entry save with the reward-screen one. This offers
    /// the room-entry save <see cref="OnRunSaveWriting"/> kept instead, for as
    /// long as the game has written nothing since the victory — the reward
    /// screen and the map that follows it, until the next room is entered.
    /// </summary>
    public static RoomRestartAvailability DescribeRefight()
    {
        try
        {
            if (_restartInProgress) return Blocked("already restarting");
            if (Replay.Playback.ReplayPlaybackGuard.SuppressTracking) return Blocked("a replay is playing");

            var run = RunManager.Instance;
            if (run == null || !run.IsInProgress || run.IsGameOver) return Blocked("no run in progress");
            if (run.IsCleaningUp) return Blocked("run is shutting down");
            if (run.NetService == null || run.NetService.Type != NetGameType.Singleplayer)
                return Blocked("singleplayer only");
            if (CombatManager.Instance?.IsInProgress == true) return Blocked("fight still running");

            var point = FindRoomEntryPoint(run);
            // A kept Ancient is the restart row's to offer, not a refight.
            if (point == null || point.RoomNoun == AncientBonus) return Blocked("no won fight to refight");

            return point.RoomNoun == "event"
                ? new RoomRestartAvailability("event", null, RefightTheEvent, RestartKind.RoomEntry)
                : new RoomRestartAvailability("combat", null, RefightTheCombat, RestartKind.RoomEntry);
        }
        catch (Exception e)
        {
            CoreMain.Logger.Error($"RoomResetter: refight availability check failed: {e}");
            return Blocked("unavailable");
        }
    }

    /// <summary>Fire-and-forget refight. Returns false without touching the live run if none is possible.</summary>
    public static bool RequestRefight(string source)
    {
        var availability = DescribeRefight();
        if (!availability.CanRestart)
        {
            CoreMain.Logger.Info(
                $"RoomResetter: refight refused ({availability.BlockedReason}, source={source})");
            return false;
        }

        _restartInProgress = true;
        TaskHelper.RunSafely(RestartAsync(availability.RoomNoun!, availability.Kind, source));
        return true;
    }

    /// <summary>
    /// Called from <c>RunSaveSnapshotPatch</c> at every run save the game
    /// writes, ahead of <see cref="RunTracker.OnRunSaveWriting"/>.
    ///
    /// At a combat-victory save, and at the one a finished Ancient writes, the
    /// file on disk and the run-save snapshot are both still the room's opening
    /// state — nothing writes while a fight or an event runs — and this is the
    /// last moment either exists: the game is about to overwrite the save, and
    /// the tracker is about to replace the snapshot. For a fight the progress
    /// state is kept too, because <c>UpdateProgressAfterCombatWon</c> runs
    /// after this save and would otherwise count the win twice when it is won
    /// again. Any other save moves the run past the room, so it forgets the
    /// point.
    /// </summary>
    public static void OnRunSaveWriting(AbstractRoom? preFinishedRoom)
    {
        if (Replay.Playback.ReplayPlaybackGuard.SuppressTracking) return;

        // Whatever this save is, the previous point is now stale: either the
        // run has moved past its room, or this save replaces it (and a
        // stale one must not survive a capture that fails below).
        ForgetRoomEntryPoint();
        // Ancients are the only events the game ever saves as pre-finished.
        if (preFinishedRoom is not (CombatRoom or EventRoom)) return;
        bool ancient = preFinishedRoom is EventRoom;
        string what = ancient ? "ancient bonus not re-pickable" : "fight not refightable";

        try
        {
            var run = RunManager.Instance;
            if (run?.NetService == null || run.NetService.Type != NetGameType.Singleplayer) return;

            var state = run.State;
            if (state == null) return;

            if (!RunTracker.TryPeekRunSaveSnapshot(out var runId, out var recordPoint, out var recordJson))
            {
                CoreMain.Logger.Info($"RoomResetter: {what} (no room-entry snapshot)");
                return;
            }

            var supersedingPoint = RunTracker.DescribeRunSavePoint(state);
            if (supersedingPoint == null || supersedingPoint == recordPoint)
            {
                CoreMain.Logger.Info(
                    $"RoomResetter: {what} (snapshot [{recordPoint}] is not a room-entry snapshot)");
                return;
            }

            var read = SaveManager.Instance.LoadRunSave();
            if (!read.Success || read.SaveData == null)
            {
                CoreMain.Logger.Info(
                    $"RoomResetter: {what} (run save unreadable: {read.Status} {read.ErrorMessage})");
                return;
            }

            var save = read.SaveData;
            // The save being kept has to be the room's opening state.
            // A pre-finished one (a second fight at the same map point) would
            // replay the wrong thing.
            if (save.PreFinishedRoom != null || save.StartTime != run._startTime)
            {
                CoreMain.Logger.Info(
                    $"RoomResetter: {what} (run save on disk is not this room's opening state)");
                return;
            }

            string? progressJson = null;
            if (!ancient)
            {
                var progress = SaveManager.Instance.Progress.ToSerializable();
                progress.SchemaVersion = SaveManager.Instance.GetLatestSchemaVersion<SerializableProgress>();
                progressJson = SaveManager.ToJson(progress);
            }

            var point = new RoomEntryRestorePoint
            {
                ProfileId = SaveManager.Instance.CurrentProfileId,
                GameStartTime = save.StartTime,
                RunId = runId,
                RunSave = SaveManager.ToJson(save),
                Progress = progressJson,
                RecordSnapshot = recordJson,
                RecordSavePoint = recordPoint,
                SupersedingSavePoint = supersedingPoint,
                RoomNoun = ancient ? AncientBonus : state.BaseRoom is EventRoom ? "event" : "combat",
            };
            RunStorage.SaveRoomEntryRestorePoint(point);
            _roomEntryPoint = point;
            _roomEntryPointLoaded = true;

            CoreMain.LogDebug(
                $"RoomResetter: kept room-entry save for {(ancient ? "re-picking the ancient bonus" : "a refight")} (run={runId}, [{recordPoint}] -> [{supersedingPoint}])");
        }
        catch (Exception e)
        {
            ForgetRoomEntryPoint();
            CoreMain.Logger.Error($"RoomResetter: room-entry capture failed: {e}");
        }
    }

    private static RoomEntryRestorePoint? _roomEntryPoint;
    private static bool _roomEntryPointLoaded;

    /// <summary>
    /// The kept room-entry save, if the game is still on the victory save it
    /// was kept at. Stale points are deleted.
    /// </summary>
    private static RoomEntryRestorePoint? FindRoomEntryPoint(RunManager run)
    {
        if (!_roomEntryPointLoaded)
        {
            _roomEntryPoint = RunStorage.LoadRoomEntryRestorePoint();
            _roomEntryPointLoaded = true;
        }

        var point = _roomEntryPoint;
        if (point == null) return null;

        if (SaveManager.Instance.CurrentProfileId != point.ProfileId
            || run._startTime != point.GameStartTime)
        {
            ForgetRoomEntryPoint();
            return null;
        }

        // Between the victory save and CombatEnded the tracker holds no
        // snapshot at all. That is not staleness, just not yet.
        var (snapshotRunId, snapshotPoint) = RunTracker.CurrentRunSaveSnapshotPoint;
        if (snapshotRunId == null) return null;

        if (snapshotRunId != point.RunId || snapshotPoint != point.SupersedingSavePoint)
        {
            ForgetRoomEntryPoint();
            return null;
        }

        return point;
    }

    private static void ForgetRoomEntryPoint()
    {
        RunStorage.DeleteRoomEntryRestorePoint();
        _roomEntryPoint = null;
        _roomEntryPointLoaded = true;
    }

    /// <summary>
    /// Keep what a loss is about to destroy. Called from the
    /// <c>RunManager.OnEnded</c> prefix, which is ahead of every one of its
    /// side effects: the progress update, the history entry (and SpireLens'
    /// <see cref="RunTracker.OnRunEnded"/>, which hangs off it), and the save
    /// deletion.
    /// </summary>
    public static void CaptureDeathRestorePoint(RunManager run, bool isVictory)
    {
        // A replayed death is not the user's; its run save is not theirs either.
        if (Replay.Playback.ReplayPlaybackGuard.SuppressTracking) return;
        // OnEnded does its bookkeeping once per run; a repeat call changes
        // nothing and must not replace the real pre-death capture with a
        // post-death one.
        if (isVictory || run._runHistoryWasUploaded) return;
        if (!run.ShouldSave || run.IsAbandoned) return;
        if (run.NetService == null || run.NetService.Type != NetGameType.Singleplayer) return;

        var state = run.State;
        if (state == null) return;

        // Without a rewind target for the run record, restoring the game would
        // leave SpireLens holding a finished run and minting a second record
        // for the replay. Refuse up front, as the live restart does.
        var runId = RunTracker.RunIdWithRunSaveSnapshot;
        if (runId == null)
        {
            CoreMain.Logger.Info("RoomResetter: death not undoable (no room-entry snapshot)");
            return;
        }

        var read = SaveManager.Instance.LoadRunSave();
        if (!read.Success || read.SaveData == null)
        {
            CoreMain.Logger.Info(
                $"RoomResetter: death not undoable (run save unreadable: {read.Status} {read.ErrorMessage})");
            return;
        }

        var save = read.SaveData;
        var progress = SaveManager.Instance.Progress.ToSerializable();
        progress.SchemaVersion = SaveManager.Instance.GetLatestSchemaVersion<SerializableProgress>();
        var (noun, note) = DescribeReplayAfterDeath(state, save);

        var point = new DeathRestorePoint
        {
            ProfileId = SaveManager.Instance.CurrentProfileId,
            GameStartTime = save.StartTime,
            RunId = runId,
            RunSave = SaveManager.ToJson(save),
            Progress = SaveManager.ToJson(progress),
            RoomNoun = noun,
            ReplayNote = note,
        };
        RunStorage.SaveDeathRestorePoint(point);
        _deathRestorePoint = point;
        _deathRestorePointLoaded = true;

        CoreMain.Logger.Info(
            $"RoomResetter: kept pre-death save for {noun} (run={runId}, game_start_time={save.StartTime})");
    }

    private static DeathRestorePoint? _deathRestorePoint;
    private static bool _deathRestorePointLoaded;

    /// <summary>
    /// The kept pre-death state, if it still describes the most recent thing
    /// that happened. A later run (a run save on disk, or a newer history
    /// entry) or another profile makes it stale, and a stale one is deleted:
    /// restoring it would roll progress back over runs played since.
    /// </summary>
    private static DeathRestorePoint? FindDeathRestorePoint(RunManager? run, out string blocked)
    {
        blocked = run?.IsGameOver == true ? "nothing kept from before this death" : "no run in progress";
        if (run?.IsCleaningUp == true)
        {
            blocked = "run is shutting down";
            return null;
        }

        if (!_deathRestorePointLoaded)
        {
            _deathRestorePoint = RunStorage.LoadDeathRestorePoint();
            _deathRestorePointLoaded = true;
        }

        var point = _deathRestorePoint;
        if (point == null) return null;

        var saves = SaveManager.Instance;
        if (saves.CurrentProfileId != point.ProfileId) return null;

        // On the game-over screen the dead run is still loaded, and it has to
        // be the run this point was kept for.
        if (run?.IsInProgress == true && run._startTime != point.GameStartTime) return null;

        bool superseded = saves.HasRunSave
            || saves.GetAllRunHistoryNames().Any(name =>
                long.TryParse(Path.GetFileNameWithoutExtension(name), out var startTime)
                && startTime > point.GameStartTime);
        if (superseded)
        {
            ForgetDeathRestorePoint();
            return null;
        }

        return point;
    }

    private static void ForgetDeathRestorePoint()
    {
        RunStorage.DeleteDeathRestorePoint();
        _deathRestorePoint = null;
        _deathRestorePointLoaded = true;
    }

    /// <summary>
    /// What replaying <paramref name="save"/> brings back, judged from the room
    /// the player died in. A death has no live combat to consult, so where the
    /// replay lands comes from the save itself.
    /// </summary>
    private static (string Noun, string Note) DescribeReplayAfterDeath(RunState state, SerializableRun save)
    {
        bool savedAfterAFight = save.PreFinishedRoom != null;
        return state.BaseRoom switch
        {
            CombatRoom => savedAfterAFight
                ? ("combat rewards", ToTheRewardScreen)
                : ("combat", FromTheStart),
            EventRoom { IsPreFinished: true } => ("event", AfterItResolved),
            EventRoom => savedAfterAFight
                ? ("event rewards", ToTheRewardScreen)
                : ("event", FromTheStart),
            _ => ("room", FromTheStart),
        };
    }

    /// <summary>
    /// Reverse the game's own record of the death: put the progress save back
    /// as it was before the loss was counted, and remove the history entry the
    /// loss wrote. The run writes that entry again when it really ends.
    /// </summary>
    private static void UndoRecordedDeath(DeathRestorePoint point, ProgressState progressBeforeDeath)
    {
        var saves = SaveManager.Instance;
        saves.Progress = progressBeforeDeath;
        saves.SaveProgressFile();

        var history = saves._runHistorySaveManager;
        var entry = Path.Combine(history.HistoryPath, $"{point.GameStartTime}.run");
        if (history._saveStore.FileExists(entry))
            history._saveStore.DeleteFile(entry);
    }

    /// <summary>The noun for an Ancient's offer, both before and after it is picked.</summary>
    internal const string AncientBonus = "ancient bonus";

    private const string FromTheStart =
        "replays it from the start, undoing everything you did here";
    private const string ToTheRewardScreen =
        "replays the reward screen, so you can pick again";
    private const string AfterItResolved =
        "replays from just after it resolved";
    private const string RepickTheBonus =
        "brings the choice back, undoing the bonus you picked";
    private const string RefightTheCombat =
        "replays the fight from the start, undoing the win and its rewards";
    private const string RefightTheEvent =
        "replays the event from the start, undoing the fight it started and its rewards";

    private static RoomRestartAvailability Available(string roomNoun, string replayNote)
        => new(roomNoun, null, replayNote);

    private static RoomRestartAvailability Blocked(string reason) => new(null, reason);

    /// <summary>
    /// Whether a combat room has been entered at the map point the player is
    /// standing on. True for a plain fight, and for an event that pushed a
    /// combat room on top of itself.
    /// </summary>
    private static bool FoughtAtCurrentMapPoint(RunState state)
    {
        var here = state.CurrentMapPointHistoryEntry;
        if (here == null) return false;
        return here.HasRoomOfType(RoomType.Monster)
            || here.HasRoomOfType(RoomType.Elite)
            || here.HasRoomOfType(RoomType.Boss);
    }

    private static async Task RestartAsync(
        string roomNoun, RestartKind kind, string source, CombatRewinder.Session? rewind = null)
    {
        bool rewindFailed = false;
        try
        {
            // Read and deserialize BEFORE any teardown. A missing or corrupt
            // save must abort with the live run untouched, not after we have
            // already destroyed it.
            SerializableRun save;
            DeathRestorePoint? death = null;
            ProgressState? progressBeforeDeath = null;
            RoomEntryRestorePoint? roomEntry = null;
            ProgressState? progressBeforeWin = null;
            if (kind == RestartKind.RoomEntry)
            {
                roomEntry = RunManager.Instance == null ? null : FindRoomEntryPoint(RunManager.Instance);
                if (roomEntry == null)
                {
                    CoreMain.Logger.Error("RoomResetter: kept room-entry save is gone; nothing changed");
                    return;
                }

                var keptRun = SaveManager.FromJson<SerializableRun>(roomEntry.RunSave);
                if (!keptRun.Success || keptRun.SaveData == null)
                {
                    CoreMain.Logger.Error(
                        $"RoomResetter: room-entry save unreadable ({keptRun.Status}); nothing changed");
                    return;
                }

                save = keptRun.SaveData;
                if (roomEntry.Progress != null)
                {
                    var keptProgress = SaveManager.FromJson<SerializableProgress>(roomEntry.Progress);
                    if (!keptProgress.Success || keptProgress.SaveData == null)
                    {
                        CoreMain.Logger.Error(
                            $"RoomResetter: progress kept with the room-entry save unreadable ({keptProgress.Status}); nothing changed");
                        return;
                    }

                    progressBeforeWin = ProgressState.FromSerializable(keptProgress.SaveData, new DeserializationContext());
                }
            }
            else if (kind == RestartKind.UndoDeath)
            {
                death = FindDeathRestorePoint(RunManager.Instance, out var blocked);
                if (death == null)
                {
                    CoreMain.Logger.Error($"RoomResetter: pre-death save gone ({blocked}); nothing changed");
                    return;
                }

                var keptRun = SaveManager.FromJson<SerializableRun>(death.RunSave);
                var keptProgress = SaveManager.FromJson<SerializableProgress>(death.Progress);
                if (!keptRun.Success || keptRun.SaveData == null
                    || !keptProgress.Success || keptProgress.SaveData == null)
                {
                    CoreMain.Logger.Error(
                        $"RoomResetter: pre-death save unreadable (run={keptRun.Status}, progress={keptProgress.Status}); nothing changed");
                    return;
                }

                save = keptRun.SaveData;
                progressBeforeDeath = ProgressState.FromSerializable(keptProgress.SaveData, new DeserializationContext());
            }
            else
            {
                var read = SaveManager.Instance.LoadRunSave();
                if (!read.Success || read.SaveData == null)
                {
                    CoreMain.Logger.Error(
                        $"RoomResetter: cannot read run save ({read.Status} {read.ErrorMessage}); live run left alone");
                    return;
                }

                save = read.SaveData;
            }

            var runState = RunState.FromSerializable(save);

            var game = NGame.Instance;
            if (game == null)
            {
                CoreMain.Logger.Error("RoomResetter: NGame.Instance is null; live run left alone");
                return;
            }

            string from = kind switch
            {
                RestartKind.UndoDeath => "pre-death save",
                RestartKind.RoomEntry => "kept room-entry save",
                _ => "run save",
            };
            CoreMain.Logger.Info(
                $"RoomResetter: restarting {roomNoun} from {from} (source={source}, " +
                $"floor={save.MapPointHistory?.Count}, pre_finished_room={save.PreFinishedRoom?.RoomType.ToString() ?? "none"})");

            // Per-phase timing, because the remaining cost after the fades is
            // the game's own reload work and it is worth knowing which part
            // dominates before trying to cut any of it.
            var total = Stopwatch.StartNew();
            var phase = Stopwatch.StartNew();

            NAudioManager.Instance?.StopMusic();
            await game.Transition.FadeOut(FadeOutSeconds);
            var fadeOutMs = phase.ElapsedMilliseconds; phase.Restart();
            if (rewind != null)
            {
                CoreMain.Logger.Info($"RoomResetter: this restart is a rewind ({rewind.Describe()})");
                rewind.Begin();
            }

            // Rewind SpireLens' own record to the point the save describes —
            // room entry, or just after a won fight when the save on disk holds
            // a pre-finished room. Deliberately here: every path that can abort with the
            // live run untouched is above, and CleanUp below is the point of no
            // return, so the record and the game commit to the rewind together.
            bool rewound = kind switch
            {
                RestartKind.UndoDeath =>
                    RunTracker.RollBackEndedRunToLastRunSave(death!.RunId, $"{roomNoun} restart after death"),
                RestartKind.RoomEntry => RunTracker.RollBackToRoomEntry(
                    roomEntry!.RunId,
                    roomEntry.RecordSnapshot,
                    roomEntry.RecordSavePoint,
                    $"{roomNoun} restart from room entry"),
                _ => RunTracker.RollBackToLastRunSave($"{roomNoun} restart"),
            };
            if (!rewound)
            {
                CoreMain.Logger.Error(
                    "RoomResetter: run record rewind failed after the availability check passed; "
                    + "aborting so the record cannot double-count this room");
                await game.Transition.FadeIn(FadeInSeconds);
                return;
            }
            // The game's own records of the death go back at the same commit
            // point as the run record.
            if (death != null)
                UndoRecordedDeath(death, progressBeforeDeath!);
            // Likewise the game's own count of the win: the fight's encounter
            // and enemy wins went into progress after the victory save, and
            // winning the refight counts them again.
            if (progressBeforeWin != null)
            {
                SaveManager.Instance.Progress = progressBeforeWin;
                SaveManager.Instance.SaveProgressFile();
            }
            var rollBackMs = phase.ElapsedMilliseconds; phase.Restart();

            // Frees RunManager.State so SetUpSavedSingleplayer will accept the
            // reloaded state, and suppresses any further save of the abandoned
            // attempt on the way out.
            RunManager.Instance.CleanUp();
            var cleanUpMs = phase.ElapsedMilliseconds; phase.Restart();

            // Note: this awaits SaveManager.IncrementNumReloads, which writes
            // the run save to disk before returning.
            Replay.ReplayRecorder.SetPendingLoadReason(death != null
                ? Replay.ReplayFormat.LoadReasonDeathUndo
                : Replay.ReplayFormat.LoadReasonRoomRestart);
            await RunManager.Instance.SetUpSavedSingleplayer(runState, save);
            var setUpMs = phase.ElapsedMilliseconds; phase.Restart();

            // SetUpSavedSingleplayer has written the run save back to disk, so
            // the death (or the win, or the pick) is undone for good; any later restart is
            // the ordinary kind.
            if (death != null)
                ForgetDeathRestorePoint();
            if (roomEntry != null)
                ForgetRoomEntryPoint();

            game.ReactionContainer.InitializeNetworking(new NetSingleplayerGameService());

            // Asset preload, NRun scene rebuild, map load, room entry and the
            // normal room intro all happen inside here.
            await game.LoadRun(runState, save.PreFinishedRoom);
            var loadRunMs = phase.ElapsedMilliseconds; phase.Restart();

            if (rewind != null)
            {
                rewindFailed = await rewind.ReplayAsync() == CombatRewinder.Outcome.NeedsCleanRestart;
                rewind.End();
                phase.Restart();
            }

            await game.Transition.FadeIn(FadeInSeconds);
            var fadeInMs = phase.ElapsedMilliseconds;

            CoreMain.Logger.Info(
                $"RoomResetter: {roomNoun} restart complete in {total.ElapsedMilliseconds}ms " +
                $"(fade_out={fadeOutMs}ms, roll_back={rollBackMs}ms, clean_up={cleanUpMs}ms, " +
                $"set_up_saved={setUpMs}ms, load_run={loadRunMs}ms, fade_in={fadeInMs}ms)");
        }
        catch (Exception e)
        {
            CoreMain.Logger.Error($"RoomResetter: {roomNoun} restart failed: {e}");
        }
        finally
        {
            // Again for every path that left early; ending twice is harmless.
            rewind?.End();
            _restartInProgress = false;
        }

        // The replay ran into a choice the player never made. Answering it for
        // them would put it in their stats, so start the fight over instead.
        if (rewindFailed) Request("rewind that could not be completed");
    }
}
