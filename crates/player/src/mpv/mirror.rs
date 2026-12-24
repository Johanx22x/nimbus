// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the worker knows of mpv: the snapshot, the current load and its
//! watch clock, kept up to date from mpv's events. No I/O: the worker
//! feeds it events with the time they were read, and sends what it
//! queues ([`Out`]). So the rules here are tested without mpv.

use std::time::Instant;

use crate::clock::{Sample, WatchClock, WatchProgress};
use crate::contract::{
    Control, EndReason, ExternalTrack, LoadId, PlayerEvent, SeekTo, Snapshot, chapter_target,
};
use crate::ipc::{
    ChapterList, EndReason as MpvEnd, Event, MediaTime, PlaylistEntryId, Property, PropertyValue,
    Step, TrackList,
};

/// What the worker sends, in order.
#[derive(Debug, PartialEq)]
pub(super) enum Out {
    /// Publish this state now, whatever the rate: the state as it was
    /// when it was queued, so the one before [`PlayerEvent::Ended`]
    /// still shows mpv running and the one before
    /// [`PlayerEvent::Exited`] does not.
    State(Box<Snapshot>),
    /// An event.
    Event(PlayerEvent),
}

/// A load mpv was given.
pub(super) struct Current {
    pub(super) load: LoadId,
    pub(super) entry: Option<PlaylistEntryId>,
    /// mpv began loading this entry (`start-file`): the next
    /// `file-loaded` is its own, not a replaced file's.
    started: bool,
    clock: WatchClock,
    /// External tracks (subtitle or not), added once the file loads.
    tracks: Vec<(bool, ExternalTrack)>,
}

pub(super) struct Mirror {
    pub(super) state: Snapshot,
    pub(super) current: Option<Current>,
    /// The state changed since it was last published.
    pub(super) dirty: bool,
    out: Vec<Out>,
}

impl Mirror {
    pub(super) fn new() -> Self {
        Self {
            state: Snapshot::default(),
            current: None,
            dirty: false,
            out: Vec::new(),
        }
    }

    /// What was queued since the last call.
    pub(super) fn take_out(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.out)
    }

    pub(super) fn emit(&mut self, event: PlayerEvent) {
        self.out.push(Out::Event(event));
    }

    /// The load the state is about.
    pub(super) fn load(&self) -> Option<LoadId> {
        self.current.as_ref().map(|c| c.load)
    }

    // Loads.

    /// A load is being sent to mpv.
    pub(super) fn begin(&mut self, load: LoadId, start: Option<MediaTime>) {
        self.state.new_load(Some(load));
        self.state.idle = false;
        self.state.position = start;
        self.dirty = true;
    }

    /// mpv took the load sent after [`Mirror::begin`].
    pub(super) fn loading(
        &mut self,
        load: LoadId,
        entry: Option<PlaylistEntryId>,
        clock: WatchClock,
        tracks: Vec<(bool, ExternalTrack)>,
    ) {
        self.current = Some(Current {
            load,
            entry,
            started: false,
            clock,
            tracks,
        });
    }

    /// A load that never became current ended.
    pub(super) fn refused(&mut self, load: LoadId, reason: EndReason) {
        if self.state.load == Some(load) {
            self.state.new_load(None);
            self.dirty = true;
        }
        self.emit(PlayerEvent::Ended {
            load,
            reason,
            progress: WatchProgress::default(),
        });
    }

    /// Ends the current load, if any.
    pub(super) fn finish(&mut self, reason: EndReason) {
        let Some(current) = self.current.take() else {
            return;
        };
        self.state.new_load(None);
        self.dirty = true;
        self.flush();
        self.emit(PlayerEvent::Ended {
            load: current.load,
            reason,
            progress: current.clock.progress(),
        });
    }

    /// The process is gone: the load ends, and the exit is reported.
    pub(super) fn gone(&mut self, reason: EndReason, exit: PlayerEvent) {
        self.finish(reason);
        self.state.new_load(None);
        self.state.running = false;
        self.state.idle = true;
        self.dirty = true;
        self.flush();
        self.emit(exit);
    }

    fn flush(&mut self) {
        self.out.push(Out::State(Box::new(self.state.clone())));
    }

    // Events from mpv.

    /// An event from mpv. Returns the load and its external tracks when
    /// the current file has just loaded: the worker adds them, then
    /// reports [`PlayerEvent::FileLoaded`].
    pub(super) fn event(
        &mut self,
        now: Instant,
        event: Event,
    ) -> Option<(LoadId, Vec<(bool, ExternalTrack)>)> {
        match event {
            Event::StartFile { entry } => {
                if let Some(current) = &mut self.current
                    && (current.entry.is_none() || current.entry == entry)
                {
                    current.started = true;
                }
            }
            Event::FileLoaded => return self.file_loaded(),
            Event::PlaybackRestart => {
                if let Some(load) = self.load()
                    && self.state.loaded
                {
                    self.emit(PlayerEvent::PlaybackRestart { load });
                }
            }
            Event::Seek => {
                if let Some(current) = &mut self.current {
                    current.clock.interrupt();
                }
            }
            Event::EndFile { reason, entry, .. } => {
                let ours = self
                    .current
                    .as_ref()
                    .is_some_and(|c| c.entry.is_none() || c.entry == entry);
                if ours {
                    self.finish(match reason {
                        MpvEnd::Error => EndReason::Failed,
                        MpvEnd::Quit => EndReason::Quit,
                        _ => EndReason::Stopped,
                    });
                }
            }
            Event::PropertyChange {
                property, value, ..
            } => self.property(now, property, value.as_ref()),
            _ => {}
        }
        None
    }

    fn file_loaded(&mut self) -> Option<(LoadId, Vec<(bool, ExternalTrack)>)> {
        let current = self.current.as_mut()?;
        if !current.started || self.state.loaded {
            return None;
        }
        self.state.loaded = true;
        self.dirty = true;
        Some((current.load, std::mem::take(&mut current.tracks)))
    }

    pub(super) fn property(
        &mut self,
        now: Instant,
        property: Property,
        value: Option<&PropertyValue>,
    ) {
        if property != Property::TimePos {
            // Time the clock up to now with the state before the change.
            self.sample(now);
        }
        let was_eof = self.state.eof;
        let s = &mut self.state;
        match (property, value) {
            (Property::TimePos, v) => s.position = time(v),
            (Property::Duration, v) => s.duration = time(v),
            (Property::Pause, v) => s.paused = flag(v),
            (Property::PausedForCache, v) => s.buffering = flag(v),
            (Property::Seeking, v) => s.seeking = flag(v),
            (Property::IdleActive, v) => s.idle = flag(v),
            (Property::EofReached, v) => s.eof = flag(v),
            (Property::TrackList, Some(PropertyValue::Tracks(t))) => s.tracks.clone_from(t),
            (Property::TrackList, _) => s.tracks = TrackList::default(),
            (Property::ChapterList, Some(PropertyValue::Chapters(c))) => s.chapters.clone_from(c),
            (Property::ChapterList, _) => s.chapters = ChapterList::default(),
            (Property::Chapter, Some(PropertyValue::Chapter(c))) => s.chapter = *c,
            (Property::Chapter, _) => s.chapter = None,
            (Property::Speed, Some(PropertyValue::Number(n))) => s.speed = *n,
            (Property::Volume, Some(PropertyValue::Number(n))) => s.volume = *n,
            (Property::Mute, v) => s.muted = flag(v),
            (Property::MediaTitle, Some(PropertyValue::Text(t))) => s.title.clone_from(t),
            (Property::MediaTitle, _) => s.title = None,
            _ => return,
        }
        self.dirty = true;
        if self.state.eof && !was_eof && self.state.loaded {
            if let Some(current) = &mut self.current {
                current.clock.end_of_file();
            }
            self.after_clock();
            if let Some(load) = self.load() {
                self.emit(PlayerEvent::EndReached { load });
            }
        }
        self.sample(now);
    }

    // The watch clock.

    pub(super) fn sample(&mut self, now: Instant) {
        let sample = Sample {
            position: self.state.position,
            duration: self.state.duration,
            playing: self.state.playing(),
            speed: self.state.speed,
        };
        if let Some(current) = &mut self.current {
            current.clock.sample(now, &sample);
        }
        self.after_clock();
    }

    fn after_clock(&mut self) {
        let Some(current) = &self.current else {
            return;
        };
        let progress = current.clock.progress();
        let newly = progress.watched && !self.state.progress.watched;
        let load = current.load;
        if progress != self.state.progress {
            self.state.progress = progress;
            self.dirty = true;
        }
        if newly {
            self.emit(PlayerEvent::Watched { load, progress });
        }
    }

    /// Where a control the user worked takes playback, when it is a seek
    /// forward that counts as theirs: computed before it is sent.
    pub(super) fn seek_target(&self, control: Control) -> Option<f64> {
        let position = self.state.position.map_or(0.0, MediaTime::as_secs);
        match control {
            Control::Seek { to, .. } => Some(match to {
                SeekTo::Absolute(t) => t.as_secs(),
                SeekTo::Relative(d) => position + d,
            }),
            Control::Chapter(Step::Next) => chapter_target(&self.state, Step::Next),
            _ => None,
        }
    }

    /// The user's seek to `to` went through.
    pub(super) fn user_seek(&mut self, to: f64) {
        let mut to = to.max(0.0);
        if let Some(d) = self.state.duration {
            to = to.min(d.as_secs());
        }
        if let (Some(current), Some(to)) = (&mut self.current, MediaTime::from_secs(to)) {
            current.clock.user_seek(to);
        }
        self.after_clock();
    }
}

fn time(v: Option<&PropertyValue>) -> Option<MediaTime> {
    match v {
        Some(PropertyValue::Time(t)) => Some(*t),
        _ => None,
    }
}

fn flag(v: Option<&PropertyValue>) -> bool {
    matches!(v, Some(PropertyValue::Flag(true)))
}

#[cfg(test)]
mod tests;
