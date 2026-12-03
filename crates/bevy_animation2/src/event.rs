//! Native `EntityEvent`-based animation timeline events and playback lifecycle events.

use alloc::sync::Arc;
use bevy_ecs::{entity::Entity, event::EntityEvent, system::Commands};
use core::{
    fmt::{self, Debug, Formatter},
    iter, slice,
};

use crate::{
    clip::AnimationClip,
    playback::{AnimationTime, RepeatAnimation},
    target::AnimationTargetId,
};

/// A typed animation event triggered via Bevy's native [`EntityEvent`] mechanism.
///
/// Unlike legacy custom triggers, [`AnimationEvent<E>`] requires no proc-macro
/// crate and no `unsafe` code, and delivers the event timestamp, effective blend
/// weight, and originating clip node entity directly to observers.
#[derive(EntityEvent, Clone, Debug)]
pub struct AnimationEvent<E: Clone + Send + Sync + 'static> {
    /// The target entity (for [`AnimationClip::add_event_to_target`]) or the
    /// [`AnimationRoot`](crate::graph::AnimationRoot) entity (for [`AnimationClip::add_event`]).
    #[event_target]
    pub entity: Entity,
    /// The [`AnimationClipNode`](crate::graph::AnimationClipNode) entity that fired this event.
    pub clip_node: Entity,
    /// The timestamp in the clip where the event was scheduled.
    pub time: f32,
    /// The effective weight of the clip node when the event fired.
    pub weight: f32,
    /// The user event payload.
    pub event: E,
}

/// Lifecycle [`EntityEvent`] triggered on an
/// [`AnimationClipNode`](crate::graph::AnimationClipNode) when playback begins
/// (first tick or after replay).
#[derive(EntityEvent, Clone, Copy, Debug)]
pub struct AnimationStarted {
    /// The clip node entity that started playing.
    #[event_target]
    pub entity: Entity,
}

/// Lifecycle [`EntityEvent`] triggered on an
/// [`AnimationClipNode`](crate::graph::AnimationClipNode) whenever it completes
/// a cycle and continues looping.
#[derive(EntityEvent, Clone, Copy, Debug)]
pub struct AnimationLooped {
    /// The clip node entity that looped.
    #[event_target]
    pub entity: Entity,
    /// Total cumulative completion count after this tick.
    pub completions: u32,
}

/// Lifecycle [`EntityEvent`] triggered on an
/// [`AnimationClipNode`](crate::graph::AnimationClipNode) when it finishes
/// according to its [`RepeatAnimation`] setting.
#[derive(EntityEvent, Clone, Copy, Debug)]
pub struct AnimationFinishedEvent {
    /// The clip node entity that finished playing.
    #[event_target]
    pub entity: Entity,
}

/// Identifies whether an event is attached to the animation root or to a specific
/// [`AnimationTargetId`].
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy)]
pub(crate) enum AnimationEventTarget {
    Root,
    Node(AnimationTargetId),
}

/// Type-erased animation event callback stored in an [`AnimationClip`].
pub(crate) type EventTriggerFn = Arc<dyn Fn(&mut Commands, Entity, Entity, f32, f32) + Send + Sync>;

/// A timestamped event callback stored sorted by `time` inside an [`AnimationClip`].
#[derive(Clone)]
pub(crate) struct TimedAnimationEvent {
    pub(crate) time: f32,
    pub(crate) trigger: EventTriggerFn,
}

impl Debug for TimedAnimationEvent {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("TimedAnimationEvent")
            .field("time", &self.time)
            .finish()
    }
}

/// Slice view over all [`TimedAnimationEvent`]s that fired during the most recent tick.
#[derive(Debug, Clone)]
pub(crate) struct TriggeredEvents<'a> {
    direction: TriggeredEventsDir,
    lower: &'a [TimedAnimationEvent],
    upper: &'a [TimedAnimationEvent],
}

#[derive(Debug, Clone, Copy)]
enum TriggeredEventsDir {
    Forward,
    Reverse,
    ForwardLooping,
    ReverseLooping,
}

impl<'a> TriggeredEvents<'a> {
    pub(crate) fn from_playback(
        target: AnimationEventTarget,
        clip: &'a AnimationClip,
        time: &AnimationTime,
        speed: f32,
        repeat: RepeatAnimation,
    ) -> Option<Self> {
        let events = clip.events_for(&target)?;
        let reverse = time.is_effectively_reversed(speed);
        let is_finished = time.is_finished(repeat);

        // Return early if the animation already finished on an earlier tick.
        if is_finished && !time.just_completed() {
            return None;
        }

        let looping = time.just_completed() && !is_finished;
        let direction = match (reverse, looping) {
            (false, false) => TriggeredEventsDir::Forward,
            (false, true) => TriggeredEventsDir::ForwardLooping,
            (true, false) => TriggeredEventsDir::Reverse,
            (true, true) => TriggeredEventsDir::ReverseLooping,
        };

        let last_time = time.last_seek_time()?;
        let this_time = time.seek_time();

        let (lower, upper) = match direction {
            TriggeredEventsDir::Forward => {
                let start = events.partition_point(|e| e.time < last_time);
                if is_finished {
                    (&events[start..], &events[0..0])
                } else {
                    let end = events.partition_point(|e| e.time < this_time);
                    (&events[start..end], &events[0..0])
                }
            }
            TriggeredEventsDir::Reverse => {
                let end = events.partition_point(|e| e.time <= last_time);
                if is_finished {
                    (&events[..end], &events[0..0])
                } else {
                    let start = events.partition_point(|e| e.time <= this_time);
                    (&events[start..end], &events[0..0])
                }
            }
            TriggeredEventsDir::ForwardLooping => {
                let upper_start = events.partition_point(|e| e.time < last_time);
                let lower_end = events.partition_point(|e| e.time < this_time);
                (&events[..lower_end], &events[upper_start..])
            }
            TriggeredEventsDir::ReverseLooping => {
                let lower_end = events.partition_point(|e| e.time <= last_time);
                let upper_start = events.partition_point(|e| e.time <= this_time);
                (&events[..lower_end], &events[upper_start..])
            }
        };

        Some(Self {
            direction,
            lower,
            upper,
        })
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.lower.is_empty() && self.upper.is_empty()
    }

    pub(crate) fn iter(&self) -> TriggeredEventsIter<'_> {
        match self.direction {
            TriggeredEventsDir::Forward => TriggeredEventsIter::Forward(self.lower.iter()),
            TriggeredEventsDir::Reverse => TriggeredEventsIter::Reverse(self.lower.iter().rev()),
            TriggeredEventsDir::ForwardLooping => TriggeredEventsIter::ForwardLooping {
                upper: self.upper.iter(),
                lower: self.lower.iter(),
            },
            TriggeredEventsDir::ReverseLooping => TriggeredEventsIter::ReverseLooping {
                lower: self.lower.iter().rev(),
                upper: self.upper.iter().rev(),
            },
        }
    }
}

pub(crate) enum TriggeredEventsIter<'a> {
    Forward(slice::Iter<'a, TimedAnimationEvent>),
    Reverse(iter::Rev<slice::Iter<'a, TimedAnimationEvent>>),
    ForwardLooping {
        upper: slice::Iter<'a, TimedAnimationEvent>,
        lower: slice::Iter<'a, TimedAnimationEvent>,
    },
    ReverseLooping {
        lower: iter::Rev<slice::Iter<'a, TimedAnimationEvent>>,
        upper: iter::Rev<slice::Iter<'a, TimedAnimationEvent>>,
    },
}

impl<'a> Iterator for TriggeredEventsIter<'a> {
    type Item = &'a TimedAnimationEvent;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Forward(it) => it.next(),
            Self::Reverse(rev) => rev.next(),
            Self::ForwardLooping { upper, lower } => upper.next().or_else(|| lower.next()),
            Self::ReverseLooping { lower, upper } => lower.next().or_else(|| upper.next()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playback::SeekMode;
    use alloc::vec::Vec;

    #[derive(Clone)]
    struct Ping;

    #[track_caller]
    fn assert_events(
        time: &AnimationTime,
        speed: f32,
        repeat: RepeatAnimation,
        clip: &AnimationClip,
        expected: impl Into<Vec<f32>>,
    ) {
        let got: Vec<f32> = TriggeredEvents::from_playback(
            AnimationEventTarget::Root,
            clip,
            time,
            speed,
            repeat,
        )
        .map(|ev| ev.iter().map(|t| t.time).collect())
        .unwrap_or_default();
        assert_eq!(expected.into(), got);
    }

    #[test]
    fn test_multiple_events_same_timestamp() {
        let mut time = AnimationTime::new();
        let mut clip = AnimationClip::default();
        clip.set_duration(1.0);
        clip.add_event(0.5, Ping);
        clip.add_event(0.5, Ping);
        clip.add_event(0.5, Ping);

        assert_events(&time, 1.0, RepeatAnimation::Forever, &clip, []);
        time.advance(0.8, 1.0, RepeatAnimation::Forever, clip.duration());
        assert_events(&time, 1.0, RepeatAnimation::Forever, &clip, [0.5, 0.5, 0.5]);

        clip.add_event(1.0, Ping);
        clip.add_event(0.0, Ping);
        clip.add_event(1.0, Ping);
        clip.add_event(0.0, Ping);

        time.advance(0.4, 1.0, RepeatAnimation::Forever, clip.duration());
        assert_events(
            &time,
            1.0,
            RepeatAnimation::Forever,
            &clip,
            [1.0, 1.0, 0.0, 0.0],
        );
    }

    #[test]
    fn test_forward_and_reverse_events() {
        let mut time = AnimationTime::new();
        let mut clip = AnimationClip::default();
        clip.add_event(0.2, Ping);
        clip.add_event(0.0, Ping);
        assert_eq!(clip.duration(), 0.2);

        assert_events(&time, 1.0, RepeatAnimation::Never, &clip, []);
        time.advance(0.1, 1.0, RepeatAnimation::Never, clip.duration());
        assert_events(&time, 1.0, RepeatAnimation::Never, &clip, [0.0]);
        time.advance(0.1, 1.0, RepeatAnimation::Never, clip.duration());
        assert_events(&time, 1.0, RepeatAnimation::Never, &clip, [0.2]);
        time.advance(0.1, 1.0, RepeatAnimation::Never, clip.duration());
        assert_events(&time, 1.0, RepeatAnimation::Never, &clip, []);

        // Reverse from end
        time.replay();
        time.seek(0.2, SeekMode::Silent);
        assert_events(&time, -1.0, RepeatAnimation::Never, &clip, []);
        time.advance(0.1, -1.0, RepeatAnimation::Never, clip.duration());
        assert_events(&time, -1.0, RepeatAnimation::Never, &clip, [0.2]);
        time.advance(0.1, -1.0, RepeatAnimation::Never, clip.duration());
        assert_events(&time, -1.0, RepeatAnimation::Never, &clip, []);
        time.advance(0.1, -1.0, RepeatAnimation::Never, clip.duration());
        assert_events(&time, -1.0, RepeatAnimation::Never, &clip, [0.0]);
        time.advance(0.1, -1.0, RepeatAnimation::Never, clip.duration());
        assert_events(&time, -1.0, RepeatAnimation::Never, &clip, []);
    }

    #[test]
    fn test_zero_duration_events() {
        let mut time = AnimationTime::new();
        let mut clip = AnimationClip::default();
        clip.add_event(0.0, Ping);
        assert_eq!(clip.duration(), 0.0);

        time.advance(0.1, 1.0, RepeatAnimation::Never, clip.duration());
        assert_events(&time, 1.0, RepeatAnimation::Never, &clip, [0.0]);
        time.advance(0.1, 1.0, RepeatAnimation::Never, clip.duration());
        assert_events(&time, 1.0, RepeatAnimation::Never, &clip, []);

        let mut loop_time = AnimationTime::new();
        loop_time.advance(0.1, 1.0, RepeatAnimation::Forever, clip.duration());
        assert_events(&loop_time, 1.0, RepeatAnimation::Forever, &clip, [0.0]);
        loop_time.advance(0.1, 1.0, RepeatAnimation::Forever, clip.duration());
        assert_events(&loop_time, 1.0, RepeatAnimation::Forever, &clip, [0.0]);
    }

    #[test]
    fn test_seek_silent_vs_trigger_events() {
        let mut time = AnimationTime::new();
        let mut clip = AnimationClip::default();
        clip.set_duration(1.0);
        clip.add_event(0.5, Ping);

        time.seek(0.8, SeekMode::Silent);
        assert_events(&time, 1.0, RepeatAnimation::Never, &clip, []);

        time.seek(0.0, SeekMode::Silent);
        time.seek(0.8, SeekMode::TriggerEvents);
        assert_events(&time, 1.0, RepeatAnimation::Never, &clip, [0.5]);
    }
}
