using System;
using System.Collections.Generic;
using Godot;
using MegaCrit.Sts2.Core.Combat;
using MegaCrit.Sts2.Core.Rooms;
using MegaCrit.Sts2.Core.Runs;

namespace SpireLens.Core;

/// <summary>
/// Context-aware restart buttons, shown only where a restart is what the
/// player is likely to want:
///
/// <list type="bullet">
/// <item>during a fight — "Restart combat" (<see cref="RoomResetter.Describe"/>);</item>
/// <item>after a won fight, until the next room — "Refight" (<see cref="RoomResetter.DescribeRefight"/>)
/// and "Redo rewards" (<see cref="RoomResetter.Describe"/>, which replays the reward-screen save);</item>
/// <item>on the game-over screen — "Undo death".</item>
/// </list>
///
/// Shops, events and rest sites get no button; their restart stays in the
/// SpireLens menu. Every button takes two clicks, the first only arming it,
/// because each one discards play. Hidden by the "Show restart buttons"
/// setting.
///
/// Built from plain Godot nodes on its own CanvasLayer, re-evaluated on a
/// short timer rather than hooked into each screen: the contexts come and go
/// with combat, room and game-over transitions that have no single event, and
/// <see cref="RoomResetter"/>'s availability checks are already the source of
/// truth for what can run. A generation counter stops an orphaned Core's
/// timer chain after a hot reload.
/// </summary>
internal static class RestartButtons
{
    // Above the game's own screens, below the SpireLens menu (1000) and the
    // hot-reload toast.
    private const int Layer = 90;
    private const double PollSeconds = 0.3;
    private const double ArmedSeconds = 4.0;

    private static readonly Color ArmedColor = new(1f, 0.68f, 0.4f);
    private static readonly Color IdleColor = new(1f, 1f, 1f, 0.85f);

    private enum RestartAction
    {
        RestartRoom,
        Refight,
        UndoDeath,
    }

    private sealed record ButtonSpec(RestartAction Action, string Label, string Tooltip);

    private static CanvasLayer? _layer;
    private static VBoxContainer? _column;
    private static readonly Dictionary<RestartAction, Button> Buttons = new();
    private static int _generation;
    private static RestartAction? _armed;
    private static DateTime _armedAt;
    private static string _lastSignature = "";

    public static void Initialize()
    {
        Shutdown();
        if (Engine.GetMainLoop() is not SceneTree tree) return;

        Build(tree);
        int generation = _generation;
        Schedule(tree, generation);
    }

    public static void Shutdown()
    {
        _generation++;
        _armed = null;
        _lastSignature = "";
        Buttons.Clear();
        if (_layer != null && GodotObject.IsInstanceValid(_layer))
            _layer.QueueFree();
        _layer = null;
        _column = null;
    }

    private static void Schedule(SceneTree tree, int generation)
    {
        tree.CreateTimer(PollSeconds, processAlways: true).Timeout += () =>
        {
            if (generation != _generation) return;
            try { Refresh(); }
            catch (Exception e) { CoreMain.LogDebug($"RestartButtons: refresh failed: {e.Message}"); }
            if (generation == _generation && GodotObject.IsInstanceValid(tree))
                Schedule(tree, generation);
        };
    }

    private static void Build(SceneTree tree)
    {
        _layer = new CanvasLayer { Name = "SpireLensRestartButtons", Layer = Layer, Visible = false };

        // Top right, under the game's top bar: clear of the hand, the piles,
        // the end-turn button and the reward and game-over panels, which all
        // sit lower or centred.
        _column = new VBoxContainer
        {
            Name = "Column",
            MouseFilter = Control.MouseFilterEnum.Ignore,
            GrowHorizontal = Control.GrowDirection.Begin,
        };
        _column.AddThemeConstantOverride("separation", 8);
        _column.SetAnchorsPreset(Control.LayoutPreset.TopRight);
        _column.OffsetRight = -24;
        _column.OffsetTop = 128;
        _layer.AddChild(_column);

        foreach (var action in new[] { RestartAction.RestartRoom, RestartAction.Refight, RestartAction.UndoDeath })
        {
            var button = new Button
            {
                Name = action.ToString(),
                Visible = false,
                FocusMode = Control.FocusModeEnum.None,
                MouseDefaultCursorShape = Control.CursorShape.PointingHand,
                CustomMinimumSize = new Vector2(220, 44),
            };
            button.AddThemeFontSizeOverride("font_size", 19);
            var chosen = action;
            button.Pressed += () => OnPressed(chosen);
            _column.AddChild(button);
            Buttons[action] = button;
        }

        tree.Root.CallDeferred(Node.MethodName.AddChild, _layer);
    }

    /// <summary>What to show right now, top to bottom. Empty means nothing.</summary>
    private static List<ButtonSpec> CurrentSpecs()
    {
        var specs = new List<ButtonSpec>();
        var options = RuntimeOptionsProvider.Current;
        if (options.ShowRestartButtons == false) return specs;
        if (SpireLensOptionsMenu.IsOpen) return specs;

        var run = RunManager.Instance;
        if (run == null) return specs;

        // Dead, on the game-over screen. Back on the main menu the undo is
        // still in the SpireLens menu; a button there would linger for good.
        if (run.IsGameOver)
        {
            var death = RoomResetter.Describe();
            if (death.CanRestart && death.UndoesDeath)
                specs.Add(new ButtonSpec(RestartAction.UndoDeath, "Undo death", $"Restart this {death.RoomNoun}: {death.ReplayNote}"));
            return specs;
        }

        if (!run.IsInProgress) return specs;

        bool fighting = CombatManager.Instance?.IsInProgress == true;
        var restart = RoomResetter.Describe();

        if (fighting)
        {
            if (restart.CanRestart)
                specs.Add(new ButtonSpec(
                    RestartAction.RestartRoom,
                    restart.RoomNoun == "combat" ? "Restart combat" : $"Restart {restart.RoomNoun}",
                    $"Restart this {restart.RoomNoun}: {restart.ReplayNote}"));
            return specs;
        }

        var refight = RoomResetter.DescribeRefight();
        if (refight.CanRestart)
            specs.Add(new ButtonSpec(
                RestartAction.Refight,
                refight.RoomNoun == "combat" ? "Refight" : $"Replay {refight.RoomNoun}",
                refight.ReplayNote ?? ""));

        // Only the reward-screen replay: shops, events and rest sites keep
        // their restart in the SpireLens menu. The won fight's room has to be
        // the one standing, too: a combat room just entered, before its fight
        // starts, also reads as "combat rewards" to Describe for a moment.
        if (restart.CanRestart
            && restart.RoomNoun is "combat rewards" or "event rewards"
            && (run.State?.CurrentRoom is CombatRoom { IsPreFinished: true }
                || run.State?.BaseRoom is CombatRoom { IsPreFinished: true }))
            specs.Add(new ButtonSpec(RestartAction.RestartRoom, "Redo rewards", restart.ReplayNote ?? ""));

        return specs;
    }

    private static void Refresh()
    {
        if (_layer == null || !GodotObject.IsInstanceValid(_layer)) return;

        var specs = CurrentSpecs();

        if (_armed != null
            && (DateTime.UtcNow - _armedAt).TotalSeconds > ArmedSeconds)
            _armed = null;
        if (_armed != null && !specs.Exists(s => s.Action == _armed))
            _armed = null;

        // Rewriting the same text every poll is harmless, but skipping it
        // keeps a hovered button from flickering its tooltip.
        string signature = string.Join("|", specs.ConvertAll(s => $"{s.Action}:{s.Label}:{s.Tooltip}"))
            + $"|armed={_armed}";
        if (signature == _lastSignature) return;
        _lastSignature = signature;

        foreach (var (action, button) in Buttons)
        {
            if (!GodotObject.IsInstanceValid(button)) continue;
            var spec = specs.Find(s => s.Action == action);
            button.Visible = spec != null;
            if (spec == null) continue;

            bool armed = _armed == action;
            button.Text = armed ? $"{spec.Label}  —  click again" : spec.Label;
            button.TooltipText = spec.Tooltip;
            button.Modulate = armed ? ArmedColor : IdleColor;
        }

        _layer.Visible = specs.Count > 0;
    }

    private static void OnPressed(RestartAction action)
    {
        try
        {
            if (_armed != action)
            {
                _armed = action;
                _armedAt = DateTime.UtcNow;
                _lastSignature = "";
                Refresh();
                return;
            }

            _armed = null;
            _lastSignature = "";
            bool started = action == RestartAction.Refight
                ? RoomResetter.RequestRefight("restart button")
                : RoomResetter.Request("restart button");
            if (!started)
                CoreMain.Logger.Info($"RestartButtons: {action} did not start");
            Refresh();
        }
        catch (Exception e)
        {
            CoreMain.Logger.Error($"RestartButtons: {action} failed: {e}");
        }
    }
}
