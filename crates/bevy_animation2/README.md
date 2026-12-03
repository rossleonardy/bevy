# `bevy_animation2`

An ECS-native animation crate for [Bevy Engine](https://bevy.org) built with `#![forbid(unsafe_code)]`.

## Highlights

- **ECS Tree Blend Graphs**: Blend nodes (`AnimationClipNode`, `BlendNode`, `AdditiveBlendNode`, `SubtractiveBlendNode`) are ordinary entities linked by a strict tree `BlendChildOf` / `BlendChildren` relationship with unified `AnimationWeight` components.
- **Native Target Relationships**: `AnimatedBy` / `AnimatedTargets` relationships with cached `TargetBindingIndex` lookups and a zero-boilerplate self-target shortcut (`AnimationTargetId::SELF`).
- **Typed Parallel Evaluation**: Per-component `register_animated_component::<C>()` systems eliminate `EntityMutExcept` and `.ambiguous_with_all()`.
- **Opt-In `AnimationPose<C>`**: Direct `&mut C` fast path by default, with an opt-in `AnimationPose<C>` staged buffer for modifiers that need pre-commit snapshots.
- **Native `EntityEvent`s**: `AnimationEvent<E>` plus lifecycle events (`AnimationStarted`, `AnimationLooped`, `AnimationFinishedEvent`) with no proc-macro crate and no `unsafe` code.
- **Per-Blend-Node Transitions**: `PlayTransition` observer + `TransitionState` / `FadeOut` components with `EaseFunction` support, allowing independent concurrent transitions on separate layers.
- **Composable Masks & Property Filters**: Non-inverted, unlimited `AnimationMask` + `AnimationMaskGroups` (with `HierarchyPropagatePlugin`) + `PropertyFilter`.
- **5-Stage Pipeline**: `CompileGraphs -> GraphControl -> AdvanceTime -> SampleAndMix -> PostProcessPose -> CommitAndEvents`, supporting `PostUpdate`, `FixedPostUpdate`, and `Manual` schedules.
