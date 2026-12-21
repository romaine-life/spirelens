using System;
using HarmonyLib;
using MegaCrit.Sts2.Core.Rooms;
using MegaCrit.Sts2.Core.Saves.Managers;

namespace SpireLens.Core.Patches;

/// <summary>
/// Takes the run record's rewind target at the instant the game writes
/// <c>current_run.save</c>.
///
/// This overload is where every gameplay save is actually serialized: map-node
/// entry (<c>EnterMapPointInternal</c>), combat victory and a finished Ancient
/// event all reach it through <c>SaveManager.SaveRun</c>, which first awaits
/// any save still in flight. The prefix runs in the same synchronous segment as
/// the method's own <c>RunManager.ToSave</c>, so the snapshot and the save
/// describe the same moment. The method's write condition is mirrored, because
/// a save it skips leaves the previous one on disk and the snapshot must keep
/// matching that one.
///
/// Whatever the game replays from this save — room creation, room-entry hooks,
/// the visit itself — then happens after the snapshot, so rewinding to it on a
/// room restart or a main-menu Continue cannot count any of it twice.
///
/// It also gives <see cref="RoomResetter"/> its one chance to keep a won
/// fight refightable and a picked Ancient bonus re-pickable: at the victory or
/// finished-Ancient save the file on disk is still the room's opening state,
/// and a moment later it is not.
/// </summary>
[HarmonyPatch(typeof(RunSaveManager), nameof(RunSaveManager.SaveRun), new[] { typeof(AbstractRoom) })]
public static class RunSaveSnapshotPatch
{
    [HarmonyPrefix]
    public static void Prefix(AbstractRoom? preFinishedRoom)
    {
        try
        {
            // Replay keyframes: the game reaches this prefix at every save
            // point even with ShouldSave off (the write is skipped inside).
            Replay.Playback.ReplayPlayer.OnGameSavePoint(preFinishedRoom);
            Replay.Playback.ReplayPlaybackGuard.OnSavePoint(preFinishedRoom);
            if (!RunTracker.GameWritesRunSave()) return;
            // First: at a victory or finished-Ancient save it keeps the
            // room-entry save and the room-entry snapshot, which the tracker
            // is about to replace.
            // Its own try: a failed room-entry capture must never cost the
            // tracker's snapshot below.
            try { RoomResetter.OnRunSaveWriting(preFinishedRoom); }
            catch (Exception e) { CoreMain.Logger.Error($"RunSaveSnapshotPatch: room-entry capture failed: {e}"); }
            RunTracker.OnRunSaveWriting(preFinishedRoom);
        }
        catch (Exception e)
        {
            CoreMain.LogDebug($"RunSaveSnapshotPatch failed: {e.Message}");
        }
    }
}
