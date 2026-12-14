using System;
using System.Reflection;
using HarmonyLib;
using MegaCrit.Sts2.Core.Entities.Creatures;
using MegaCrit.Sts2.Core.Models.Powers;

namespace SpireLens.Core.Patches;

/// <summary>
/// Observes the HP loss a Buffer stack actually zeroes. Buffer's own modifier
/// returns 0 for its owner, so the prevented amount is the drop across this
/// call — post-Block unblocked HP loss, not the attack's printed or intended
/// damage.
///
/// v0.115 added a trailing <c>DamagePreviewTiming timing</c> parameter and
/// started calling the modifier for damage previews as well. The target is
/// found by name so either signature binds (CI compiles against an older
/// sts2.dll), and only real damage (<c>timing == None</c>, which is 0) arms a
/// prevention: a preview spends no charge.
/// </summary>
[HarmonyPatch]
internal static class BufferPowerModifyHpLostStatsPatch
{
    private const int TimingArgIndex = 5;

    [HarmonyTargetMethod]
    public static MethodBase TargetMethod()
        => AccessTools.DeclaredMethod(
            typeof(BufferPower),
            nameof(BufferPower.ModifyHpLostAfterOstyLate));

    [HarmonyPostfix]
    public static void Postfix(
        BufferPower __instance,
        object[] __args,
        decimal __result)
    {
        try
        {
            if (__args.Length > TimingArgIndex
                && Convert.ToInt32(__args[TimingArgIndex]) != 0)
            {
                return;
            }

            if (__args[0] is not Creature target || __args[1] is not decimal amount)
                return;

            RunTracker.ArmBufferDamagePrevention(
                __instance,
                target,
                amount,
                __result);
        }
        catch (Exception e)
        {
            CoreMain.LogDebug(
                $"BufferPowerModifyHpLostStatsPatch failed: {e.Message}");
        }
    }
}

/// <summary>
/// Confirms the charge the modifier above consumed. The game dispatches this
/// callback only for modifiers that actually changed the amount, which is what
/// makes it the honest "a charge was spent" signal rather than the modifier
/// call itself.
///
/// Recorded on the prefix, before the power's own <c>PowerCmd.Decrement</c>:
/// that command early-returns while combat is ending, so waiting for it would
/// drop preventions that genuinely stopped HP loss in the killing-blow window.
/// </summary>
[HarmonyPatch(
    typeof(BufferPower),
    nameof(BufferPower.AfterModifyingHpLostAfterOsty))]
internal static class BufferPowerAfterModifyingHpLostStatsPatch
{
    [HarmonyPrefix]
    public static void Prefix(BufferPower __instance)
    {
        try
        {
            RunTracker.RecordBufferChargeSpent(__instance);
        }
        catch (Exception e)
        {
            CoreMain.LogDebug(
                $"BufferPowerAfterModifyingHpLostStatsPatch failed: {e.Message}");
        }
    }
}
