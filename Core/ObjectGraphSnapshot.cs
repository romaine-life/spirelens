using System;
using System.Collections.Generic;
using System.Linq;
using System.Reflection;
using System.Runtime.CompilerServices;

namespace SpireLens.Core;

/// <summary>
/// Remembers the contents of every object reachable from some roots, and can
/// write them back into those same objects.
///
/// Nothing is replaced by a copy: a restored list, card or power is the very
/// object it was, so every reference to it anywhere stays right. An object
/// created since is simply no longer pointed at, and one dropped since is
/// pointed at again with its old contents.
///
/// What is left alone:
///   * objects <see cref="Policy.IsOpaque"/> names (engine objects, services,
///     running tasks), whose own contents are never read or written;
///   * fields holding tasks and other threading objects, which keep their
///     current value: whatever is waiting on them is waiting now;
///   * event subscribers that are engine nodes. Events get their remembered
///     subscribers back except those, and keep the nodes subscribed now.
/// </summary>
internal sealed class ObjectGraphSnapshot
{
    /// <summary>What the walk needs to know about the host's types.</summary>
    /// <param name="IsOpaque">Never look inside objects of this type.</param>
    /// <param name="IsOpaqueObject">Never look inside this particular object.</param>
    /// <param name="IsNode">An engine object with a lifetime of its own.</param>
    /// <param name="IsNodeAlive">Whether such an object still exists.</param>
    internal sealed record Policy(
        Func<Type, bool> IsOpaque,
        Func<object, bool> IsOpaqueObject,
        Func<object, bool> IsNode,
        Func<object, bool> IsNodeAlive);

    private static readonly Func<object, object> ShallowCopy = typeof(object)
        .GetMethod("MemberwiseClone", BindingFlags.Instance | BindingFlags.NonPublic)!
        .CreateDelegate<Func<object, object>>();

    private const BindingFlags OwnFields = BindingFlags.Instance | BindingFlags.Public
        | BindingFlags.NonPublic | BindingFlags.DeclaredOnly;

    private enum FieldRole { Value, Event, Delegate }

    private sealed record RestoredField(FieldInfo Info, FieldRole Role, bool MayHoldNode);

    /// <summary>How to treat one type. Worked out once per type.</summary>
    private sealed record TypePlan(bool Walk, RestoredField[] Restore, FieldInfo[] Follow);

    private readonly Policy _policy;
    private readonly Dictionary<Type, TypePlan> _plans;
    private readonly List<(object Target, object Copy)> _objects = new();
    private readonly List<(FieldInfo Field, object? Value)> _statics = new();

    public int ObjectCount => _objects.Count;

    private ObjectGraphSnapshot(Policy policy, Dictionary<Type, TypePlan> plans)
    {
        _policy = policy;
        _plans = plans;
    }

    /// <summary>Takes snapshots that share one policy and its per-type work.</summary>
    internal sealed class Taker(Policy policy)
    {
        private readonly Dictionary<Type, TypePlan> _plans = new();

        /// <param name="roots">Objects to start from.</param>
        /// <param name="statics">Static fields to remember along with what they reach.</param>
        public ObjectGraphSnapshot Take(IEnumerable<object?> roots, IEnumerable<FieldInfo>? statics = null)
        {
            var snapshot = new ObjectGraphSnapshot(policy, _plans);
            snapshot.Capture(roots, statics ?? []);
            return snapshot;
        }
    }

    // -------- Capture --------

    private void Capture(IEnumerable<object?> roots, IEnumerable<FieldInfo> statics)
    {
        var seen = new HashSet<object>(ReferenceEqualityComparer.Instance);
        var pending = new Stack<object>();

        void Visit(object? value)
        {
            if (value == null) return;
            var type = value.GetType();
            if (type.IsValueType)
            {
                foreach (var field in PlanFor(type).Follow) Visit(field.GetValue(value));
                return;
            }
            if (value is Delegate handler)
            {
                // Lambdas keep the variables they captured in an object of their own.
                foreach (var part in handler.GetInvocationList())
                    if (part.Target is { } target && IsClosure(target.GetType())) Visit(target);
                return;
            }
            if (!PlanFor(type).Walk || _policy.IsOpaqueObject(value)) return;
            if (seen.Add(value)) pending.Push(value);
        }

        foreach (var field in statics)
        {
            var value = field.GetValue(null);
            if (!field.IsInitOnly && !IsThreading(field.FieldType) && value is not Delegate
                && !(value != null && _policy.IsNode(value)))
                _statics.Add((field, value));
            Visit(value);
        }
        foreach (var root in roots) Visit(root);

        while (pending.Count > 0)
        {
            var target = pending.Pop();
            if (target is Array array)
            {
                _objects.Add((array, array.Clone()));
                if (HoldsReferences(array.GetType().GetElementType()!))
                    foreach (var item in array) Visit(item);
                continue;
            }

            var plan = PlanFor(target.GetType());
            if (plan.Restore.Length > 0) _objects.Add((target, ShallowCopy(target)));
            foreach (var field in plan.Follow) Visit(field.GetValue(target));
        }
    }

    // -------- Restore --------

    public void Restore()
    {
        foreach (var (field, value) in _statics) field.SetValue(null, value);
        foreach (var (target, copy) in _objects)
        {
            if (target is Array array)
            {
                Array.Copy((Array)copy, array, array.Length);
                continue;
            }
            foreach (var field in PlanFor(target.GetType()).Restore) RestoreField(field, target, copy);
        }
    }

    private void RestoreField(RestoredField field, object target, object copy)
    {
        var before = field.Info.GetValue(copy);
        if (field.Role == FieldRole.Event)
        {
            var now = (Delegate?)field.Info.GetValue(target);
            if (ReferenceEquals(before, now)) return;
            field.Info.SetValue(target, MergeSubscribers((Delegate?)before, now));
            return;
        }
        if (field.MayHoldNode && before != null && _policy.IsNode(before) && !_policy.IsNodeAlive(before))
            before = null;
        field.Info.SetValue(target, before);
    }

    private Delegate? MergeSubscribers(Delegate? before, Delegate? now)
    {
        var parts = new List<Delegate>();
        if (before != null) parts.AddRange(before.GetInvocationList().Where(d => !BelongsToNode(d)));
        if (now != null) parts.AddRange(now.GetInvocationList().Where(BelongsToNode));
        return Delegate.Combine(parts.ToArray());
    }

    private bool BelongsToNode(Delegate subscriber)
    {
        if (subscriber.Target is not { } target) return false;
        if (_policy.IsNode(target)) return true;
        return IsClosure(target.GetType())
            && target.GetType().GetFields(OwnFields).Any(f => f.GetValue(target) is { } v && _policy.IsNode(v));
    }

    // -------- Types --------

    private TypePlan PlanFor(Type type)
    {
        if (_plans.TryGetValue(type, out var known)) return known;

        bool walk = !IsLeaf(type) && !IsThreading(type) && !_policy.IsOpaque(type);
        var restore = new List<RestoredField>();
        var follow = new List<FieldInfo>();
        if (walk && !type.IsArray)
        {
            for (var level = type; level != null && level != typeof(object); level = level.BaseType)
            {
                foreach (var field in level.GetFields(OwnFields))
                {
                    var fieldType = field.FieldType;
                    if (IsThreading(fieldType) || fieldType.IsPointer || fieldType.IsByRef) continue;
                    bool isDelegate = typeof(Delegate).IsAssignableFrom(fieldType);
                    bool isEvent = isDelegate && level.GetEvent(field.Name, OwnFields) != null;
                    if (!field.IsInitOnly)
                    {
                        restore.Add(new RestoredField(
                            field,
                            isEvent ? FieldRole.Event : isDelegate ? FieldRole.Delegate : FieldRole.Value,
                            !fieldType.IsValueType && !fieldType.IsSealed));
                    }
                    if (!isEvent && HoldsReferences(fieldType)) follow.Add(field);
                }
            }
        }

        var plan = new TypePlan(walk, restore.ToArray(), follow.ToArray());
        _plans[type] = plan;
        return plan;
    }

    private static bool IsLeaf(Type type) =>
        type.IsPrimitive || type.IsEnum || type.IsPointer || type == typeof(string) || type == typeof(decimal)
        || typeof(Type).IsAssignableFrom(type) || typeof(MemberInfo).IsAssignableFrom(type);

    private static bool IsThreading(Type type) =>
        type.Namespace?.StartsWith("System.Threading", StringComparison.Ordinal) == true;

    private static bool IsClosure(Type type) =>
        type.Name.Contains("DisplayClass", StringComparison.Ordinal)
        && type.IsDefined(typeof(CompilerGeneratedAttribute), false);

    private static readonly Dictionary<Type, bool> ReferenceHolders = new();

    /// <summary>Whether a value of this declared type can lead to another object.</summary>
    private static bool HoldsReferences(Type type)
    {
        if (IsLeaf(type)) return false;
        if (!type.IsValueType) return true;
        if (ReferenceHolders.TryGetValue(type, out bool known)) return known;
        bool holds = type.GetFields(OwnFields).Any(f => f.FieldType != type && HoldsReferences(f.FieldType));
        ReferenceHolders[type] = holds;
        return holds;
    }
}
