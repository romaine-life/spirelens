using System;
using System.Collections.Generic;
using System.Linq;
using System.Reflection;
using Godot;
using HarmonyLib;
using MegaCrit.Sts2.Core.Animation;
using MegaCrit.Sts2.Core.Combat;
using MegaCrit.Sts2.Core.Entities.Creatures;
using MegaCrit.Sts2.Core.Entities.Players;
using MegaCrit.Sts2.Core.Helpers;
using MegaCrit.Sts2.Core.Nodes;
using MegaCrit.Sts2.Core.Nodes.Cards;
using MegaCrit.Sts2.Core.Nodes.Cards.Holders;
using MegaCrit.Sts2.Core.Nodes.Combat;
using MegaCrit.Sts2.Core.Nodes.HoverTips;
using MegaCrit.Sts2.Core.Nodes.Orbs;
using MegaCrit.Sts2.Core.Nodes.Potions;
using MegaCrit.Sts2.Core.Nodes.Relics;
using MegaCrit.Sts2.Core.Nodes.Rooms;

namespace SpireLens.Core;

/// <summary>
/// Makes the combat screen show a fight that <see cref="CombatUndo"/> put back.
///
/// The screen normally follows events, one change at a time. After an undo
/// there are none, so whatever stands for something that comes and goes (hand
/// cards, powers, orbs, intents, creatures) is taken down before the state
/// changes and put up again from it afterwards. The rest rereads its values.
/// Creatures still standing keep their node, so they do not blink.
/// </summary>
internal static class CombatView
{
    /// <summary>What a creature looked like, which its model does not say.</summary>
    private sealed record CreatureLook(
        bool WasDead,
        Vector2 Position,
        int Index,
        float DefaultScale,
        float TempScale,
        float Hue,
        AnimState? Animation,
        HashSet<ulong> Attachments);

    internal sealed class Look
    {
        internal readonly Dictionary<Creature, object> Creatures = new(ReferenceEqualityComparer.Instance);
    }

    public static Look Capture(CombatState state)
    {
        var look = new Look();
        if (NCombatRoom.Instance is not { } room) return look;
        foreach (var node in room._creatureNodes)
        {
            look.Creatures[node.Entity] = new CreatureLook(
                node.Entity.IsDead, node.Position, node.GetIndex(), node.Visuals.DefaultScale, node._tempScale,
                node.Visuals._hue, Settled(node._spineAnimator?._currentState),
                Attachments(node).Select(n => n.GetInstanceId()).ToHashSet());
        }
        return look;
    }

    // -------- Game members found by name --------

    // The compiler checks every other game member used here. These it cannot:
    // the reference assembly in lib/ is older than they are. MissingMembers
    // reports any the running game lacks, and undo stays off then.
    private static readonly FieldInfo? FoolCombatUi = AccessTools.DeclaredField(typeof(NCombatUi), "_foolCombatUi");
    private static readonly FieldInfo? FoolPlayer = Field(FoolCombatUi?.FieldType, "_player");
    private static readonly MethodInfo? UpdateFoolArrows = Method(FoolCombatUi?.FieldType, "UpdateArrows");
    private static readonly FieldInfo? CombatStateChanged = Field(typeof(CombatStateTracker), "CombatStateChanged");
    private static readonly MethodInfo? UpdateInteractability = Method(typeof(NCreature), "UpdateInteractability", typeof(bool));
    private static readonly MethodInfo? UpdateRelicNavigation = Method(typeof(NRelicInventory), "UpdateNavigationAfterOneFrame");
    private static readonly MethodInfo? GetNextState = Method(typeof(AnimState), "GetNextState");
    private static readonly PropertyInfo? FormVfxHolder = AccessTools.DeclaredProperty(typeof(NCreatureVisuals), "FormVfxHolder");

    internal static IEnumerable<string> MissingMembers()
    {
        if (FoolCombatUi == null) yield return "NCombatUi._foolCombatUi";
        if (FoolPlayer == null) yield return "NFoolCombatUi._player";
        if (UpdateFoolArrows == null) yield return "NFoolCombatUi.UpdateArrows()";
        if (CombatStateChanged == null) yield return "CombatStateTracker.CombatStateChanged";
        if (UpdateInteractability == null) yield return "NCreature.UpdateInteractability(bool)";
        if (UpdateRelicNavigation == null) yield return "NRelicInventory.UpdateNavigationAfterOneFrame()";
        if (GetNextState == null) yield return "AnimState.GetNextState()";
        if (FormVfxHolder == null) yield return "NCreatureVisuals.FormVfxHolder";
    }

    private static FieldInfo? Field(Type? type, string name) =>
        type == null ? null : AccessTools.DeclaredField(type, name);

    private static MethodInfo? Method(Type? type, string name, params Type[] parameters) =>
        type == null ? null : AccessTools.DeclaredMethod(type, name, parameters);

    // -------- Before the state changes --------

    /// <summary>Take down everything subscribed to objects the restored fight may not have.</summary>
    public static void Detach(Look look)
    {
        var room = NCombatRoom.Instance!;
        NHoverTipSet.Clear();
        ClearHand(room.Ui);

        // Dying creatures: their death is being undone, or was already over.
        foreach (var node in room._removingCreatureNodes.ToList()) FreeNode(node);
        room._removingCreatureNodes.Clear();

        foreach (var node in room._creatureNodes.ToList())
        {
            foreach (var power in node.Entity.Powers) node.UnsubscribeFromPower(power);
            ClearPowers(node._stateDisplay._powerContainer);
            bool same = look.Creatures.TryGetValue(node.Entity, out var known)
                && ((CreatureLook)known).WasDead == node.Entity.IsDead;
            if (same) continue;
            room._creatureNodes.Remove(node);
            FreeNode(node);
        }
    }

    private static void ClearHand(NCombatUi ui)
    {
        var hand = ui.Hand;
        hand.CancelAllCardPlay();
        foreach (var holder in hand.Holders.Concat(hand._holdersAwaitingQueue).ToList()) hand.RemoveCardHolder(holder);
        hand.FocusedHolder = null;

        foreach (var item in ui.PlayQueue._playQueue.ToList())
        {
            item.currentTween?.Kill();
            FreeNode(item.card);
        }
        ui.PlayQueue._playQueue.Clear();
        foreach (var card in ui.PlayContainer.GetChildren().OfType<NCard>().ToList()) FreeNode(card);
    }

    private static void ClearPowers(NPowerContainer container)
    {
        foreach (var power in container._powerNodes.ToList()) FreeNode(power);
        container._powerNodes.Clear();
    }

    // -------- After --------

    /// <summary>Show the state as it is now. Returns what could not be shown, or null.</summary>
    public static string? Rebuild(Look look, CombatState state, Player player)
    {
        string? problem = null;
        void Part(string name, Action show)
        {
            try { show(); }
            catch (Exception e)
            {
                problem = $"could not redraw {name}";
                CoreMain.Logger.Error($"CombatView: {name}: {e}");
            }
        }

        var room = NCombatRoom.Instance!;
        var ui = room.Ui;
        Part("creatures", () => ShowCreatures(room, look, state));
        Part("intents", () => ShowIntents(room, state));
        Part("orbs", () => ShowOrbs(room, player));
        Part("hand", () => ShowHand(ui, player));
        Part("piles", () => ShowPiles(ui));
        Part("counters", () =>
        {
            int stars = player.PlayerCombatState!.Stars;
            ui._starCounter._lerpingStarCount = stars;
            ui._starCounter.SetStarCountText(stars);
            ui._starCounter.RefreshVisibility();
            var fool = FoolCombatUi!.GetValue(ui)!;
            if (FoolPlayer!.GetValue(fool) != null) UpdateFoolArrows!.Invoke(fool, null);
        });
        Part("top bar", () => ShowTopBar(player));
        // Energy, card text and costs, health bars and block all listen to this.
        Part("values", () =>
        {
            player.PlayerCombatState!.RecalculateCardValues();
            var changed = CombatStateChanged!.GetValue(CombatManager.Instance.StateTracker) as Action<CombatState>;
            changed?.Invoke(state);
        });
        Part("end turn button", () => ui.EndTurnButton.OnTurnStarted(state));
        Part("navigation", room.UpdateCreatureNavigation);
        Part("relic bar", () => Patches.RelicBarFilterPatch.RefreshAll("undo"));
        return problem;
    }

    private static void ShowCreatures(NCombatRoom room, Look look, CombatState state)
    {
        foreach (var creature in state.Creatures)
        {
            var known = look.Creatures.TryGetValue(creature, out var value) ? (CreatureLook)value : null;
            var node = room.GetCreatureNode(creature);
            if (node == null)
            {
                // Had no node back then either (it had died and gone).
                if (known == null) continue;
                room.AddCreature(creature);
                node = room.GetCreatureNode(creature)!;
                node.SetScaleAndHue(known.DefaultScale, known.Hue);
                node.GetParent().MoveChild(node, Math.Min(known.Index, node.GetParent().GetChildCount() - 1));
            }
            else
            {
                foreach (var power in creature.Powers)
                {
                    node.SubscribeToPower(power);
                    node._stateDisplay._powerContainer.Add(power);
                }
                if (known != null)
                {
                    foreach (var extra in Attachments(node).Where(n => !known.Attachments.Contains(n.GetInstanceId())).ToList())
                        FreeNode(extra);
                    if (known.Animation is { } was && node._spineAnimator is { } animator
                        && !ReferenceEquals(Settled(animator._currentState), was))
                        animator.SetNextState(was);
                    node.Visuals.DefaultScale = known.DefaultScale;
                }
            }

            if (known != null)
            {
                node.Position = known.Position;
                node._scaleTween?.Kill();
                node._tempScale = known.TempScale;
                node.DoScaleTween(Vector2.One * known.TempScale * known.DefaultScale);
            }
            UpdateInteractability!.Invoke(node, [true]);
        }
    }

    private static void ShowIntents(NCombatRoom room, CombatState state)
    {
        var targets = state.Players.Select(p => p.Creature).ToList();
        foreach (var node in room._creatureNodes)
        {
            if (node.Entity.Monster == null || node.Entity.IsDead || node.Entity.Side != CombatSide.Enemy) continue;
            node._intentFadeTween?.Kill();
            node.UpdateIntent(targets);
            node.IntentContainer.Modulate = Colors.White;
        }
    }

    private static void ShowOrbs(NCombatRoom room, Player player)
    {
        if (room.GetCreatureNode(player.Creature)?.OrbManager is not { } manager) return;
        manager._curTween?.Kill();
        foreach (var orb in manager._orbs.ToList()) FreeNode(orb);
        manager._orbs.Clear();

        var queue = player.PlayerCombatState!.OrbQueue;
        for (int i = 0; i < queue.Capacity; i++)
        {
            var node = i < queue.Orbs.Count ? NOrb.Create(true, queue.Orbs[i]) : NOrb.Create(true);
            manager._orbContainer.AddChildSafely(node);
            manager._orbs.Add(node);
        }
        if (queue.Capacity == 0) return;
        manager.TweenLayout();
        // The layout is an animation; go straight to its end.
        manager._curTween?.CustomStep(1);
        manager.UpdateControllerNavigation();
    }

    private static void ShowHand(NCombatUi ui, Player player)
    {
        var hand = ui.Hand;
        foreach (var card in player.PlayerCombatState!.Hand.Cards) hand.Add(NCard.Create(card)!);
        hand.ForceRefreshCardIndices();
        foreach (var holder in hand.Holders)
        {
            holder.Position = holder._targetPosition;
            holder.SetAngleInstantly(holder._targetAngle);
            holder.SetScaleInstantly(holder._targetScale);
        }
    }

    private static void ShowPiles(NCombatUi ui)
    {
        var piles = ui._combatPilesContainer;
        foreach (var button in new NCombatCardPile[] { piles.DrawPile, piles.DiscardPile, piles.ExhaustPile })
        {
            if (button._pile == null) continue;
            button._currentCount = button._pile.Cards.Count;
            button._countLabel.SetTextAutoSize(button._currentCount.ToString());
        }

        // Only the exhaust pile hides itself while empty.
        var exhaust = piles.ExhaustPile;
        exhaust._positionTween?.Kill();
        exhaust.Visible = exhaust._currentCount > 0;
        if (exhaust.Visible)
        {
            exhaust.Position = exhaust._showPosition;
            exhaust.Enable();
        }
        else
        {
            exhaust.Disable();
        }
    }

    private static void ShowTopBar(Player player)
    {
        var global = NRun.Instance!.GlobalUi;
        global.TopBar.Hp.UpdateHealth(0, 0);
        var gold = global.TopBar.Gold;
        gold._currentGold = player.Gold;
        gold._additionalGold = 0;
        gold._goldLabel.SetTextAutoSize($"{player.Gold}");

        var potions = global.TopBar.PotionContainer;
        potions.GrowPotionHolders(player.MaxPotionCount);
        for (int i = 0; i < potions._holders.Count; i++)
        {
            var holder = potions._holders[i];
            holder.CancelPotionUseOrDiscard();
            var potion = i < player.PotionSlots.Count ? player.PotionSlots[i] : null;
            if (holder.Potion?.Model == potion) continue;
            if (holder.Potion is { } old)
            {
                holder.Potion = null;
                FreeNode(old);
            }
            holder._emptyPotionTween?.Kill();
            holder._emptyIcon.Modulate = Colors.White;
            if (potion == null) continue;
            var node = NPotion.Create(potion)!;
            node.Position = new Vector2(-30f, -30f);
            holder.AddPotion(node);
        }

        var relics = global.RelicInventory;
        if (!relics._relicNodes.Select(n => n.Relic.Model).SequenceEqual(player.Relics))
        {
            foreach (var node in relics._relicNodes.ToList()) FreeNode(node);
            relics._relicNodes.Clear();
            foreach (var relic in player.Relics) relics.Add(relic, startsShown: true);
            UpdateRelicNavigation!.Invoke(relics, null);
        }
        foreach (var node in relics._relicNodes)
        {
            node.RefreshAmount();
            node.RefreshStatus();
        }
    }

    // -------- Helpers --------

    /// <summary>The animation a creature comes to rest in, skipping a swing or a flinch.</summary>
    private static AnimState? Settled(AnimState? state)
    {
        for (int i = 0; i < 8 && state is { IsLooping: false }; i++)
        {
            if (GetNextState!.Invoke(state, null) is not AnimState next) break;
            state = next;
        }
        return state;
    }

    /// <summary>Effects hung on a creature, such as a form power's.</summary>
    private static IEnumerable<Node> Attachments(NCreature node) =>
        FormVfxHolder!.GetValue(node.Visuals) is Control holder ? holder.GetChildren() : [];

    private static void FreeNode(Node node)
    {
        if (!GodotObject.IsInstanceValid(node)) return;
        node.GetParent()?.RemoveChildSafely(node);
        node.QueueFreeSafely();
    }
}
