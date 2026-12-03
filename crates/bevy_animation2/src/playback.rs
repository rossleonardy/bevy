//! Playback state components and time-stepping logic for animation clip nodes.

use bevy_ecs::{component::Component, reflect::ReflectComponent};
use bevy_reflect::{prelude::ReflectDefault, Reflect};
use core::ops::Range;

/// Repetition behavior of a playing animation clip.
#[derive(Reflect, Debug, PartialEq, Eq, Copy, Clone, Default, Component)]
#[reflect(Component, Clone, Default)]
pub enum RepeatAnimation {
    /// The animation finishes after playing once.
    #[default]
    Never,
    /// The animation finishes after playing `n` times.
    Count(u32),
    /// The animation repeats indefinitely.
    Forever,
}

/// How playback wraps when repeating.
#[derive(Reflect, Debug, PartialEq, Eq, Copy, Clone, Default)]
#[reflect(Clone, Default)]
pub enum LoopMode {
    /// Wraps from end back to start (or start to end in reverse).
    #[default]
    Loop,
    /// Reverses direction at each boundary.
    PingPong,
}

/// Controls whether seeking triggers animation events between the previous and
/// new timestamps.
#[derive(Debug, PartialEq, Eq, Copy, Clone, Default)]
pub enum SeekMode {
    /// Suppresses events between the old and new timestamps.
    #[default]
    Silent,
    /// Triggers any events between the old and new timestamps on the next tick.
    TriggerEvents,
}

/// Playback speed multiplier on an [`AnimationClipNode`](crate::graph::AnimationClipNode).
///
/// Negative values play the clip in reverse.
#[derive(Component, Reflect, Debug, PartialEq, Copy, Clone)]
#[reflect(Component, Clone, Default)]
pub struct PlaybackSpeed(pub f32);

impl Default for PlaybackSpeed {
    fn default() -> Self {
        Self(1.0)
    }
}

/// Marker component indicating that an [`AnimationClipNode`](crate::graph::AnimationClipNode)
/// is currently paused.
#[derive(Component, Reflect, Debug, Default, Copy, Clone, PartialEq, Eq)]
#[reflect(Component, Clone, Default)]
pub struct AnimationPaused;

/// Marker component inserted automatically when an
/// [`AnimationClipNode`](crate::graph::AnimationClipNode) reaches its repetition limit.
#[derive(Component, Reflect, Debug, Default, Copy, Clone, PartialEq, Eq)]
#[reflect(Component, Clone, Default)]
pub struct AnimationFinished;

/// Result of advancing [`AnimationTime`] by one tick.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq)]
pub struct AdvanceOutcome {
    /// Number of new completions that occurred during this tick.
    pub completions_delta: u32,
    /// Whether the animation transitioned into the finished state on this tick.
    pub just_finished: bool,
    /// Whether the animation looped (completed at least once without finishing).
    pub just_looped: bool,
}

/// Timeline playback state for an [`AnimationClipNode`](crate::graph::AnimationClipNode).
#[derive(Component, Reflect, Debug, Clone)]
#[reflect(Component, Clone, Default)]
pub struct AnimationTime {
    /// Total active time elapsed (excluding paused/finished ticks).
    elapsed: f32,
    /// Current timestamp within the animation clip.
    seek_time: f32,
    /// Timestamp from the previous tick (or pre-seek position when seeking with
    /// [`SeekMode::TriggerEvents`]).
    last_seek_time: Option<f32>,
    /// Number of times the animation has completed a full cycle.
    completions: u32,
    /// Whether at least one completion occurred during the most recent tick.
    just_completed: bool,
    /// Whether playback is currently moving backward due to [`LoopMode::PingPong`].
    ping_pong_reversed: bool,
    /// Looping mode used when repeating.
    loop_mode: LoopMode,
    /// Optional sub-range `[start, end)` within the clip to restrict playback to.
    section: Option<Range<f32>>,
    /// Whether the effective movement on the most recent tick was reversed.
    last_tick_reversed: bool,
}

impl Default for AnimationTime {
    fn default() -> Self {
        Self::new()
    }
}

impl AnimationTime {
    /// Creates a new [`AnimationTime`] starting at `0.0`.
    pub fn new() -> Self {
        Self {
            elapsed: 0.0,
            seek_time: 0.0,
            last_seek_time: None,
            completions: 0,
            just_completed: false,
            ping_pong_reversed: false,
            loop_mode: LoopMode::Loop,
            section: None,
            last_tick_reversed: false,
        }
    }

    /// Returns the total active elapsed time in seconds.
    #[inline]
    pub fn elapsed(&self) -> f32 {
        self.elapsed
    }

    /// Returns the current timestamp inside the clip.
    #[inline]
    pub fn seek_time(&self) -> f32 {
        self.seek_time
    }

    /// Returns the timestamp from the previous tick, if any.
    #[inline]
    pub fn last_seek_time(&self) -> Option<f32> {
        self.last_seek_time
    }

    /// Returns the number of completed playback cycles.
    #[inline]
    pub fn completions(&self) -> u32 {
        self.completions
    }

    /// Returns `true` if the animation completed at least once during the last tick.
    #[inline]
    pub fn just_completed(&self) -> bool {
        self.just_completed
    }

    /// Returns the configured [`LoopMode`].
    #[inline]
    pub fn loop_mode(&self) -> LoopMode {
        self.loop_mode
    }

    /// Sets the [`LoopMode`].
    pub fn set_loop_mode(&mut self, mode: LoopMode) -> &mut Self {
        self.loop_mode = mode;
        self
    }

    /// Returns the optional playback section `[start, end)`.
    #[inline]
    pub fn section(&self) -> Option<&Range<f32>> {
        self.section.as_ref()
    }

    /// Restricts playback to a sub-range `[start, end)` of the clip.
    pub fn set_section(&mut self, section: Option<Range<f32>>) -> &mut Self {
        if let Some(ref range) = section {
            self.seek_time = self.seek_time.clamp(range.start, range.end);
        }
        self.section = section;
        self
    }

    /// Returns `true` if the animation has finished for the given `repeat` mode.
    #[inline]
    pub fn is_finished(&self, repeat: RepeatAnimation) -> bool {
        match repeat {
            RepeatAnimation::Forever => false,
            RepeatAnimation::Never => self.completions >= 1,
            RepeatAnimation::Count(n) => self.completions >= n,
        }
    }

    /// Returns `true` if the most recent playback direction (incorporating speed
    /// and [`LoopMode::PingPong`]) was reversed.
    #[inline]
    pub fn is_effectively_reversed(&self, speed: f32) -> bool {
        if self.last_seek_time.is_some() {
            self.last_tick_reversed
        } else {
            (speed < 0.0) ^ self.ping_pong_reversed
        }
    }

    /// Resets playback to the beginning of the clip (or active section) as if no
    /// time has elapsed.
    pub fn replay(&mut self) -> &mut Self {
        self.just_completed = false;
        self.completions = 0;
        self.elapsed = 0.0;
        self.last_seek_time = None;
        self.ping_pong_reversed = false;
        self.last_tick_reversed = false;
        self.seek_time = self.section.as_ref().map_or(0.0, |s| s.start);
        self
    }

    /// Seeks to `time` using the specified [`SeekMode`].
    pub fn seek(&mut self, time: f32, mode: SeekMode) -> &mut Self {
        match mode {
            SeekMode::Silent => {
                self.last_seek_time = Some(time);
                self.seek_time = time;
            }
            SeekMode::TriggerEvents => {
                self.last_seek_time = Some(self.seek_time);
                self.seek_time = time;
            }
        }
        self
    }

    /// Rewinds to the start of the clip (or active section) using the specified [`SeekMode`].
    pub fn rewind(&mut self, mode: SeekMode) -> &mut Self {
        let start = self.section.as_ref().map_or(0.0, |s| s.start);
        self.seek(start, mode)
    }

    /// Advances playback by `delta` seconds at `speed`, handling wrapping,
    /// multi-wrap large deltas, ping-pong reversal, and completion limits.
    pub fn advance(
        &mut self,
        delta: f32,
        speed: f32,
        repeat: RepeatAnimation,
        clip_duration: f32,
    ) -> AdvanceOutcome {
        self.just_completed = false;
        self.last_seek_time = Some(self.seek_time);

        let effective_speed = if self.ping_pong_reversed {
            -speed
        } else {
            speed
        };
        self.last_tick_reversed = effective_speed < 0.0;

        if self.is_finished(repeat) {
            return AdvanceOutcome::default();
        }

        let (start, end) = match &self.section {
            Some(range) => (
                range.start.clamp(0.0, clip_duration),
                range.end.clamp(0.0, clip_duration),
            ),
            None => (0.0, clip_duration),
        };
        let span = (end - start).max(0.0);

        self.elapsed += delta;
        let step = delta * effective_speed;
        let next_raw = self.seek_time + step;

        if span == 0.0 {
            if effective_speed != 0.0 && delta != 0.0 {
                self.just_completed = true;
                self.completions = self.completions.saturating_add(1);
                self.seek_time = start;
                let finished = self.is_finished(repeat);
                return AdvanceOutcome {
                    completions_delta: 1,
                    just_finished: finished,
                    just_looped: !finished,
                };
            }
            self.seek_time = start;
            return AdvanceOutcome::default();
        }

        let rel = next_raw - start;
        let wraps: u32 = if effective_speed > 0.0 && rel >= span {
            (rel / span).floor() as u32
        } else if effective_speed < 0.0 && rel < 0.0 {
            ((-rel) / span).floor() as u32 + 1
        } else {
            0
        };

        if wraps == 0 {
            self.seek_time = next_raw;
            return AdvanceOutcome::default();
        }

        let prev_completions = self.completions;
        let max_completions = match repeat {
            RepeatAnimation::Never => Some(1),
            RepeatAnimation::Count(n) => Some(n),
            RepeatAnimation::Forever => None,
        };

        let applied_wraps = match max_completions {
            Some(max) => wraps.min(max.saturating_sub(prev_completions)),
            None => wraps,
        };

        self.completions = prev_completions.saturating_add(applied_wraps);
        self.just_completed = applied_wraps > 0;

        let finished = self.is_finished(repeat);
        if finished {
            // Clamp cleanly to the completed boundary.
            self.seek_time = if effective_speed > 0.0 { end } else { start };
            return AdvanceOutcome {
                completions_delta: applied_wraps,
                just_finished: true,
                just_looped: false,
            };
        }

        match self.loop_mode {
            LoopMode::Loop => {
                self.seek_time = start + rel.rem_euclid(span);
            }
            LoopMode::PingPong => {
                let rem = rel.rem_euclid(span);
                if wraps % 2 == 1 {
                    self.ping_pong_reversed = !self.ping_pong_reversed;
                    self.seek_time = if effective_speed > 0.0 {
                        end - rem
                    } else {
                        start + (span - rem)
                    };
                } else {
                    self.seek_time = start + rem;
                }
            }
        }

        AdvanceOutcome {
            completions_delta: applied_wraps,
            just_finished: false,
            just_looped: applied_wraps > 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPS: f32 = 1e-5;

    #[test]
    fn test_multi_wrap_forward_and_reverse() {
        let mut time = AnimationTime::new();
        // Advance 2.5x clip duration in one tick.
        let outcome = time.advance(2.5, 1.0, RepeatAnimation::Forever, 1.0);
        assert_eq!(outcome.completions_delta, 2);
        assert!(outcome.just_looped);
        assert!(!outcome.just_finished);
        assert!((time.seek_time() - 0.5).abs() < EPS);

        // Reverse multi-wrap: from 0.5, step -2.2 -> -1.7 -> wraps 2 times -> 0.3
        let outcome = time.advance(2.2, -1.0, RepeatAnimation::Forever, 1.0);
        assert_eq!(outcome.completions_delta, 2);
        assert!((time.seek_time() - 0.3).abs() < EPS);
    }

    #[test]
    fn test_finish_clamps_to_boundary() {
        let mut time = AnimationTime::new();
        let outcome = time.advance(1.5, 1.0, RepeatAnimation::Never, 1.0);
        assert!(outcome.just_finished);
        assert_eq!(time.completions(), 1);
        assert_eq!(time.seek_time(), 1.0);
    }

    #[test]
    fn test_ping_pong_reverses_direction() {
        let mut time = AnimationTime::new();
        time.set_loop_mode(LoopMode::PingPong);

        // 0.0 -> 0.8
        time.advance(0.8, 1.0, RepeatAnimation::Forever, 1.0);
        assert!((time.seek_time() - 0.8).abs() < EPS);

        // 0.8 + 0.5 = 1.3 -> wraps once -> 0.7 moving backwards
        let outcome = time.advance(0.5, 1.0, RepeatAnimation::Forever, 1.0);
        assert!(outcome.just_looped);
        assert!((time.seek_time() - 0.7).abs() < EPS);

        // Next tick moves backwards: 0.7 - 0.2 = 0.5
        time.advance(0.2, 1.0, RepeatAnimation::Forever, 1.0);
        assert!((time.seek_time() - 0.5).abs() < EPS);
    }

    #[test]
    fn test_section_playback() {
        let mut time = AnimationTime::new();
        time.set_section(Some(1.0..2.0));
        assert_eq!(time.seek_time(), 1.0);

        time.advance(0.75, 1.0, RepeatAnimation::Forever, 5.0);
        assert!((time.seek_time() - 1.75).abs() < EPS);

        let outcome = time.advance(0.5, 1.0, RepeatAnimation::Forever, 5.0);
        assert!(outcome.just_looped);
        assert!((time.seek_time() - 1.25).abs() < EPS);
    }
}
