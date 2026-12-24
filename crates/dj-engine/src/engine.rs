//! The engine: two decks, the transition between them, and the mixed output.
//!
//! The host drives it in three loops, which may run on different threads behind a lock or a message queue:
//!
//! - **Load:** [`Engine::play`] a track, then [`Engine::enqueue`] the next one. `enqueue` plans the transition and
//!   returns it; the host decodes the next track from [`Transition::in_start`].
//! - **Feed:** while [`Engine::wants`] asks for frames, decode and [`Engine::push`] them, and [`Engine::end_input`] at
//!   the end of the file. The next track is fed as soon as it is queued, so it is ready when its turn comes: that is
//!   what makes the transition sample-exact.
//! - **Render:** [`Engine::render`] fills the output buffer. Transitions happen inside it, at the exact frame.
//!
//! [`Engine::drain_events`] reports what happened, stamped with the output frame it happened at.

use crate::CHANNELS;
use crate::deck::Deck;
use crate::eq::EqGains;
use crate::transition::{self, TrackPlan, Transition, TransitionKind, TransitionOptions};

pub use crate::transition::TrackId;

/// The longest stretch rendered with fixed parameters. Tempo glides and fades step at this granularity.
const BLOCK: usize = 128;
/// How far ahead the host should keep each deck fed, in seconds of track.
const BUFFER_SECONDS: f64 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// A track became audible at output frame `frame`.
    Started { id: TrackId, frame: u64 },
    /// A track stopped at `frame`: its end point, or the end of its file.
    Ended { id: TrackId, frame: u64 },
    /// A crossfade from `from` to `to` began.
    FadeStarted {
        from: TrackId,
        to: TrackId,
        kind: TransitionKind,
        frame: u64,
    },
    /// A track ran out of decoded frames before its end; it is silent until more are pushed.
    Starved { id: TrackId, frame: u64 },
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum EngineError {
    #[error("track {0} is not loaded")]
    UnknownTrack(TrackId),
    #[error("nothing is playing")]
    NothingPlaying,
    #[error("a crossfade into the next track is under way")]
    Fading,
}

#[derive(Debug)]
struct Slot {
    plan: TrackPlan,
    deck: Deck,
    /// On the playing slot: how it hands over to the next one.
    transition: Option<Transition>,
    starved: bool,
}

#[derive(Debug)]
struct Ramp {
    from: f64,
    to: f64,
    total: u64,
    done: u64,
}

impl Ramp {
    fn value(&self) -> f64 {
        let x = if self.total == 0 {
            1.0
        } else {
            (self.done as f64 / self.total as f64).min(1.0)
        };
        self.from + (self.to - self.from) * x
    }

    fn finished(&self) -> bool {
        self.done >= self.total
    }
}

#[derive(Debug)]
pub struct Engine {
    out_rate: u32,
    opts: TransitionOptions,
    key_lock: bool,
    /// The tempo every track plays at, relative to its own, outside a beat-matched fade and its glide.
    tempo: f64,
    /// The EQ on every deck.
    eq: EqGains,
    current: Option<Slot>,
    next: Option<Slot>,
    /// Crossfade progress, 0 → 1, while both decks play.
    fade: Option<Ramp>,
    /// The playing track's tempo gliding back to its own after a beat-matched fade.
    glide: Option<Ramp>,
    paused: bool,
    clock: u64,
    events: Vec<Event>,
    a: Vec<f32>,
    b: Vec<f32>,
}

impl Engine {
    #[must_use]
    pub fn new(out_rate: u32, opts: TransitionOptions) -> Self {
        crate::resample::kernel(); // now, not in the first render
        Self {
            out_rate,
            opts,
            key_lock: true,
            tempo: 1.0,
            eq: EqGains::FLAT,
            current: None,
            next: None,
            fade: None,
            glide: None,
            paused: false,
            clock: 0,
            events: Vec::new(),
            a: vec![0.0; BLOCK * CHANNELS],
            b: vec![0.0; BLOCK * CHANNELS],
        }
    }

    #[must_use]
    pub fn out_rate(&self) -> u32 {
        self.out_rate
    }

    /// Output frames rendered so far.
    #[must_use]
    pub fn clock(&self) -> u64 {
        self.clock
    }

    /// Changes how later transitions are planned. A transition already planned keeps its plan.
    pub fn set_options(&mut self, opts: TransitionOptions) {
        self.opts = opts;
    }

    /// Stops whatever plays and starts `plan`. The host feeds it from `plan.start`.
    pub fn play(&mut self, plan: TrackPlan) {
        self.stop();
        self.events.push(Event::Started {
            id: plan.id,
            frame: self.clock,
        });
        self.current = Some(self.slot(plan, None));
    }

    /// Stops and forgets both decks.
    pub fn stop(&mut self) {
        self.current = None;
        self.next = None;
        self.fade = None;
        self.glide = None;
    }

    /// Queues `plan` to follow the playing track, replacing any queued one, and returns the planned transition. The
    /// host feeds the new track from the returned [`Transition::in_start`].
    pub fn enqueue(&mut self, plan: TrackPlan) -> Result<Transition, EngineError> {
        if self.fade.is_some() {
            return Err(EngineError::Fading);
        }
        let current = self.current.as_mut().ok_or(EngineError::NothingPlaying)?;
        // A fade cannot start in the past: plan from where the track is now.
        let mut out = current.plan.clone();
        out.start = out.start.max(current.deck.position());
        // Planned as if the player's tempo were 1, so what counts as too far to beat-match is the change from that.
        let opts = TransitionOptions {
            crossfade_seconds: self.opts.crossfade_seconds * self.tempo,
            ..self.opts
        };
        let mut t = transition::plan(&out, current.deck.tempo() / self.tempo, &plan, &opts);
        t.in_tempo *= self.tempo;
        t.out_tempo *= self.tempo;
        current.deck.set_end(t.out_end);
        current.transition = Some(t);
        let start = t.in_start;
        self.next = Some(self.slot(plan, Some(start)));
        Ok(t)
    }

    /// Drops the queued track: the playing one plays to its own end.
    pub fn clear_next(&mut self) -> Result<(), EngineError> {
        if self.fade.is_some() {
            return Err(EngineError::Fading);
        }
        self.next = None;
        if let Some(c) = self.current.as_mut() {
            c.transition = None;
            c.deck.set_end(c.plan.end);
        }
        Ok(())
    }

    /// Moves the playing track to `seconds`. Its deck starts over there (the host feeds it from `seconds`), and the
    /// queued track is planned again; its new transition is returned. During a fade the playing track is the incoming
    /// one ([`Self::current`]): the outgoing one ends at once.
    pub fn seek(&mut self, seconds: f64) -> Result<Option<Transition>, EngineError> {
        self.finish_fade();
        let current = self.current.take().ok_or(EngineError::NothingPlaying)?;
        let mut plan = current.plan.clone();
        plan.start = seconds.max(0.0);
        let mut slot = self.slot(plan, None);
        slot.deck.set_tempo(current.deck.tempo());
        slot.deck.set_eq(current.deck.eq());
        self.current = Some(slot);
        match self.next.take() {
            Some(next) => self.enqueue(next.plan).map(Some),
            None => Ok(None),
        }
    }

    /// Moves the playing track's end point, as when gig preview is turned on or off for it. The queued track is
    /// planned again; its new transition is returned, and the host feeds it from the new start. During a fade it is
    /// the incoming track's end, and the fade goes on.
    pub fn set_end(&mut self, end: Option<f64>) -> Result<Option<Transition>, EngineError> {
        if self.fade.is_some()
            && let Some(next) = self.next.as_mut()
        {
            next.plan.end = end;
            next.deck.set_end(end);
            return Ok(None);
        }
        let current = self.current.as_mut().ok_or(EngineError::NothingPlaying)?;
        current.plan.end = end;
        current.transition = None;
        current.deck.set_end(end);
        match self.next.take() {
            Some(next) => self.enqueue(next.plan).map(Some),
            None => Ok(None),
        }
    }

    fn slot(&self, plan: TrackPlan, start: Option<f64>) -> Slot {
        let mut deck = Deck::new(
            self.out_rate,
            plan.sample_rate,
            start.unwrap_or(plan.start),
            plan.end,
        );
        deck.set_key_lock(self.key_lock);
        deck.set_tempo(self.tempo);
        deck.set_eq(self.eq);
        Slot {
            plan,
            deck,
            transition: None,
            starved: false,
        }
    }

    fn slot_mut(&mut self, id: TrackId) -> Result<&mut Slot, EngineError> {
        [self.current.as_mut(), self.next.as_mut()]
            .into_iter()
            .flatten()
            .find(|s| s.plan.id == id)
            .ok_or(EngineError::UnknownTrack(id))
    }

    fn slot_ref(&self, id: TrackId) -> Option<&Slot> {
        [self.current.as_ref(), self.next.as_ref()]
            .into_iter()
            .flatten()
            .find(|s| s.plan.id == id)
    }

    /// Decoded frames for track `id`, stereo at its sample rate, continuing from the last ones pushed.
    pub fn push(&mut self, id: TrackId, frames: &[f32]) -> Result<(), EngineError> {
        self.slot_mut(id)?.deck.push(frames);
        Ok(())
    }

    /// The host has pushed the last frame of track `id`.
    pub fn end_input(&mut self, id: TrackId) -> Result<(), EngineError> {
        self.slot_mut(id)?.deck.end_input();
        Ok(())
    }

    /// How many more frames (at its own rate) the host should decode and push for track `id` now; 0 when it has
    /// enough or its input has ended. `None` when the track is not loaded.
    #[must_use]
    pub fn wants(&self, id: TrackId) -> Option<usize> {
        let slot = self.slot_ref(id)?;
        if slot.deck.input_ended() {
            return Some(0);
        }
        let target = (BUFFER_SECONDS * f64::from(slot.deck.track_rate())) as usize;
        Some(target.saturating_sub(slot.deck.queued_frames()))
    }

    /// The tracks loaded now: the outgoing one first during a fade, else the playing one.
    #[must_use]
    pub fn loaded(&self) -> Vec<TrackId> {
        [self.current.as_ref(), self.next.as_ref()]
            .into_iter()
            .flatten()
            .map(|s| s.plan.id)
            .collect()
    }

    /// The playing track. From a fade's first frame it is the incoming one, as [`Event::Started`] says: the host has
    /// moved on to it, so its position is what a listener sees and a seek is meant for it.
    #[must_use]
    pub fn current(&self) -> Option<TrackId> {
        let playing = match (&self.fade, &self.next) {
            (Some(_), Some(next)) => Some(next),
            _ => self.current.as_ref(),
        };
        playing.map(|s| s.plan.id)
    }

    /// Where track `id` is, in its own seconds.
    #[must_use]
    pub fn position(&self, id: TrackId) -> Option<f64> {
        self.slot_ref(id).map(|s| s.deck.position())
    }

    #[must_use]
    pub fn tempo(&self, id: TrackId) -> Option<f64> {
        self.slot_ref(id).map(|s| s.deck.tempo())
    }

    /// Sets a track's tempo. On the playing track this also ends a glide under way.
    pub fn set_tempo(&mut self, id: TrackId, tempo: f64) -> Result<(), EngineError> {
        if self.current() == Some(id) {
            self.glide = None;
        }
        self.slot_mut(id)?.deck.set_tempo(tempo);
        Ok(())
    }

    pub fn set_eq(&mut self, id: TrackId, gains: EqGains) -> Result<(), EngineError> {
        self.slot_mut(id)?.deck.set_eq(gains);
        Ok(())
    }

    /// The player's tempo control: every track plays at `tempo` relative to its own, this one and the ones after it. A
    /// beat-matched track glides to it after its fade. During a fade the tempos are frozen, and it applies afterwards.
    pub fn set_player_tempo(&mut self, tempo: f64) {
        let tempo = tempo.clamp(0.5, 2.0);
        let change = tempo / self.tempo;
        self.tempo = tempo;
        if self.fade.is_some() {
            return;
        }
        self.glide = None;
        if let Some(current) = self.current.as_mut() {
            current.deck.set_tempo(tempo);
            if let Some(t) = current.transition.as_mut() {
                t.in_tempo *= change;
                t.out_tempo *= change;
            }
        }
        if let Some(next) = self.next.as_mut() {
            next.deck.set_tempo(tempo);
        }
    }

    /// The player's EQ control: on every deck, this track's and the ones after it.
    pub fn set_player_eq(&mut self, gains: EqGains) {
        self.eq = gains;
        for slot in [self.current.as_mut(), self.next.as_mut()]
            .into_iter()
            .flatten()
        {
            slot.deck.set_eq(gains);
        }
    }

    /// Key lock for every deck: on, tempo changes keep the pitch; off, they change it like a turntable.
    pub fn set_key_lock(&mut self, on: bool) {
        self.key_lock = on;
        for slot in [self.current.as_mut(), self.next.as_mut()]
            .into_iter()
            .flatten()
        {
            slot.deck.set_key_lock(on);
        }
    }

    pub fn pause(&mut self) {
        self.paused = true;
    }

    pub fn resume(&mut self) {
        self.paused = false;
    }

    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// What happened since the last call, oldest first.
    pub fn drain_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// Fills `out` with the next stereo frames at the output rate.
    pub fn render(&mut self, out: &mut [f32]) {
        let frames = out.len() / CHANNELS;
        if self.paused || self.current.is_none() {
            out.fill(0.0);
            if !self.paused {
                self.clock += frames as u64;
            }
            return;
        }
        let mut off = 0;
        while off < frames {
            let mut n = (frames - off).min(BLOCK);
            if self.fade.is_none() && self.next.is_some() {
                match self.frames_until_fade() {
                    Some(0) => self.start_fade(off),
                    Some(until) => n = n.min(until),
                    None => {}
                }
            }
            self.render_block(&mut out[off * CHANNELS..(off + n) * CHANNELS], off);
            off += n;
        }
        self.clock += frames as u64;
    }

    /// Output frames until the playing track reaches its fade, when one is planned.
    fn frames_until_fade(&self) -> Option<usize> {
        let current = self.current.as_ref()?;
        let t = current.transition?;
        if t.kind == TransitionKind::Gapless {
            return None;
        }
        let left = t.fade_start - current.deck.position();
        if left <= 1e-9 {
            return Some(0);
        }
        Some(
            (left / current.deck.seconds_per_output_frame())
                .ceil()
                .max(1.0) as usize,
        )
    }

    fn start_fade(&mut self, off: usize) {
        let frame = self.clock + off as u64;
        let (Some(current), Some(next)) = (self.current.as_mut(), self.next.as_mut()) else {
            return;
        };
        let Some(t) = current.transition else {
            return;
        };
        // The outgoing tempo freezes for the fade; the incoming one matches what it is now.
        self.glide = None;
        let out_tempo = current.deck.tempo();
        let in_tempo = if t.kind == TransitionKind::BeatMatched {
            t.in_tempo * out_tempo / t.out_tempo
        } else {
            t.in_tempo
        };
        next.deck.set_tempo(in_tempo);
        let left = t
            .out_end
            .map_or(0.0, |e| (e - current.deck.position()).max(0.0));
        let total = (left / current.deck.seconds_per_output_frame())
            .round()
            .max(1.0) as u64;
        self.fade = Some(Ramp {
            from: 0.0,
            to: 1.0,
            total,
            done: 0,
        });
        self.events.push(Event::FadeStarted {
            from: current.plan.id,
            to: next.plan.id,
            kind: t.kind,
            frame,
        });
        self.events.push(Event::Started {
            id: next.plan.id,
            frame,
        });
    }

    fn render_block(&mut self, out: &mut [f32], off: usize) {
        let n = out.len() / CHANNELS;
        let at = self.clock + off as u64;
        if let (Some(glide), Some(current)) = (self.glide.as_mut(), self.current.as_mut()) {
            current.deck.set_tempo(glide.value());
            glide.done += n as u64;
            if glide.finished() {
                current.deck.set_tempo(glide.to);
                self.glide = None;
            }
        }
        let Some(current) = self.current.as_mut() else {
            out.fill(0.0);
            return;
        };
        let ra = current.deck.render(&mut self.a[..n * CHANNELS]);
        note_starved(&mut self.events, current, ra.starved, at + ra.frames as u64);

        if let Some(fade) = self.fade.as_mut() {
            if let Some(next) = self.next.as_mut() {
                let rb = next.deck.render(&mut self.b[..n * CHANNELS]);
                note_starved(&mut self.events, next, rb.starved, at + rb.frames as u64);
            } else {
                self.b[..n * CHANNELS].fill(0.0);
            }
            let (a, b) = (
                self.a.as_chunks::<CHANNELS>().0,
                self.b.as_chunks::<CHANNELS>().0,
            );
            for (i, frame) in out.as_chunks_mut::<CHANNELS>().0.iter_mut().enumerate() {
                let x = if i < ra.frames {
                    ((fade.done + i as u64) as f64 / fade.total as f64).min(1.0)
                } else {
                    1.0
                };
                let (ga, gb) = equal_power(x);
                for ((y, xa), xb) in frame.iter_mut().zip(a[i]).zip(b[i]) {
                    *y = ga * xa + gb * xb;
                }
            }
            fade.done += n as u64;
        } else {
            out.copy_from_slice(&self.a[..n * CHANNELS]);
        }

        if ra.ended {
            self.hand_over(out, ra.frames, at);
        }
    }

    /// After a beat-matched fade the incoming track glides back to the player's tempo. After any other it is there
    /// already, unless the player's tempo changed meanwhile.
    fn glide_home(&mut self, incoming: &mut Slot, t: Option<Transition>) {
        if let Some(t) = t.filter(|t| t.kind == TransitionKind::BeatMatched && t.glide_beats > 0)
            && let Some(grid) = incoming.plan.grid
        {
            let from = incoming.deck.tempo();
            let seconds =
                f64::from(t.glide_beats) * grid.beat_length() / ((from + self.tempo) / 2.0);
            self.glide = Some(Ramp {
                from,
                to: self.tempo,
                total: (seconds * f64::from(self.out_rate)) as u64,
                done: 0,
            });
        } else if t.is_some_and(|t| t.kind != TransitionKind::BeatMatched) {
            incoming.deck.set_tempo(self.tempo);
        }
    }

    /// Ends a fade under way now: the outgoing track is dropped and the incoming one plays alone.
    fn finish_fade(&mut self) {
        if self.fade.is_none() || self.next.is_none() {
            return;
        }
        self.fade = None;
        let (Some(ended), Some(mut next)) = (self.current.take(), self.next.take()) else {
            return;
        };
        self.events.push(Event::Ended {
            id: ended.plan.id,
            frame: self.clock,
        });
        self.glide_home(&mut next, ended.transition);
        self.current = Some(next);
    }

    /// The playing track ended `played` frames into `out`: the next one takes over. In a fade it already plays; in a
    /// gapless transition it starts on the very next frame.
    fn hand_over(&mut self, out: &mut [f32], played: usize, at: u64) {
        let Some(ended) = self.current.take() else {
            return;
        };
        let end_frame = at + played as u64;
        self.events.push(Event::Ended {
            id: ended.plan.id,
            frame: end_frame,
        });
        let was_fading = self.fade.take().is_some();
        let Some(mut next) = self.next.take() else {
            return;
        };
        if was_fading {
            self.glide_home(&mut next, ended.transition);
        } else {
            self.events.push(Event::Started {
                id: next.plan.id,
                frame: end_frame,
            });
            let rest = &mut out[played * CHANNELS..];
            if !rest.is_empty() {
                let r = next.deck.render(rest);
                note_starved(
                    &mut self.events,
                    &mut next,
                    r.starved,
                    end_frame + r.frames as u64,
                );
                self.current = Some(next);
                if r.ended {
                    self.hand_over(out, played + r.frames, at);
                }
                return;
            }
        }
        self.current = Some(next);
    }
}

fn note_starved(events: &mut Vec<Event>, slot: &mut Slot, starved: bool, frame: u64) {
    if starved && !slot.starved {
        events.push(Event::Starved {
            id: slot.plan.id,
            frame,
        });
    }
    slot.starved = starved;
}

/// Equal-power crossfade gains at progress `x` in `[0, 1]`: the summed power stays constant.
fn equal_power(x: f64) -> (f32, f32) {
    let angle = x * std::f64::consts::FRAC_PI_2;
    (angle.cos() as f32, angle.sin() as f32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::beatgrid::Beatgrid;

    const RATE: u32 = 48_000;

    /// A track whose left channel counts frames (as `frame / 1e6`, plus `offset`) and whose right is silent.
    fn counting(frames: usize, offset: f32) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| [offset + i as f32 / 1e6, 0.0])
            .collect()
    }

    fn plan(id: TrackId, start: f64, end: Option<f64>, bpm: Option<f64>) -> TrackPlan {
        TrackPlan {
            id,
            sample_rate: RATE,
            start,
            end,
            grid: bpm.and_then(|b| Beatgrid::new(b, 0.0)),
        }
    }

    /// Feeds every loaded track from `pcm` (whole files, indexed by id) as the engine asks, and renders `frames`.
    fn run(
        engine: &mut Engine,
        pcm: &[(TrackId, Vec<f32>)],
        fed: &mut Vec<(TrackId, usize)>,
        frames: usize,
    ) -> Vec<f32> {
        let mut out = vec![0.0; frames * CHANNELS];
        for chunk in out.chunks_mut(256 * CHANNELS) {
            for id in engine.loaded() {
                let Some((_, file)) = pcm.iter().find(|(i, _)| *i == id) else {
                    continue;
                };
                let pos = match fed.iter_mut().find(|(i, _)| *i == id) {
                    Some((_, p)) => p,
                    None => {
                        // A new load: decode from its start point.
                        let start = engine.slot_ref(id).map_or(0, |s| {
                            (s.deck.position() * f64::from(RATE)).round() as usize
                        });
                        fed.push((id, start));
                        &mut fed.last_mut().unwrap().1
                    }
                };
                let want = engine.wants(id).unwrap_or(0);
                let total = file.len() / CHANNELS;
                let take = want.min(total - *pos);
                if take > 0 {
                    engine
                        .push(id, &file[*pos * CHANNELS..(*pos + take) * CHANNELS])
                        .unwrap();
                    *pos += take;
                }
                if *pos == total {
                    engine.end_input(id).unwrap();
                }
            }
            engine.render(chunk);
        }
        out
    }

    #[test]
    fn gapless_is_sample_exact() {
        let mut e = Engine::new(RATE, TransitionOptions::GAPLESS);
        let a = counting(RATE as usize * 3, 0.0);
        let b = counting(RATE as usize * 3, 0.5);
        e.play(plan(1, 0.5, Some(2.0), None));
        let t = e.enqueue(plan(2, 1.0, None, None)).unwrap();
        assert_eq!(t.kind, TransitionKind::Gapless);
        let out = run(
            &mut e,
            &[(1, a), (2, b)],
            &mut Vec::new(),
            RATE as usize * 3,
        );
        let left: Vec<f32> = out.as_chunks::<CHANNELS>().0.iter().map(|f| f[0]).collect();
        // 1.5 s of track 1 from 0.5 s, then track 2 from 1.0 s on the very next frame.
        let switch = RATE as usize * 3 / 2;
        let expect = |j: usize| -> f32 {
            if j < switch {
                (RATE as usize / 2 + j) as f32 / 1e6
            } else {
                0.5 + (RATE as usize + j - switch) as f32 / 1e6
            }
        };
        for j in [
            0,
            1,
            switch - 2,
            switch - 1,
            switch,
            switch + 1,
            switch + 10_000,
        ] {
            assert!(
                (left[j] - expect(j)).abs() < 1e-6,
                "frame {j}: {} vs {}",
                left[j],
                expect(j)
            );
        }
        let events = e.drain_events();
        assert!(
            events.contains(&Event::Ended {
                id: 1,
                frame: switch as u64
            }),
            "{events:?}"
        );
        assert!(
            events.contains(&Event::Started {
                id: 2,
                frame: switch as u64
            }),
            "{events:?}"
        );
    }

    /// A click track: a short burst on every beat, on the left channel for track 1 and the right for track 2, so the
    /// beats of both can be found in the mix.
    fn clicks(seconds: f64, bpm: f64, channel: usize) -> Vec<f32> {
        let frames = (seconds * f64::from(RATE)) as usize;
        let mut pcm = vec![0.0; frames * CHANNELS];
        let beat = 60.0 / bpm * f64::from(RATE);
        let mut n = 0.0;
        while (n * beat) as usize + 32 < frames {
            let at = (n * beat).round() as usize;
            for k in 0..32 {
                pcm[(at + k) * CHANNELS + channel] = 0.9;
            }
            n += 1.0;
        }
        pcm
    }

    fn onsets(out: &[f32], channel: usize, from: usize, to: usize) -> Vec<usize> {
        let mut found = Vec::new();
        let mut last = 0;
        for j in from..to {
            if out[j * CHANNELS + channel].abs() > 0.2 && (found.is_empty() || j - last > 2_000) {
                found.push(j);
            }
            if out[j * CHANNELS + channel].abs() > 0.2 {
                last = j;
            }
        }
        found
    }

    #[test]
    fn beat_matched_fade_lines_up_the_beats() {
        let mut e = Engine::new(RATE, TransitionOptions::default());
        // Key lock off: the tempo change is pure resampling, so beats land to the frame.
        e.set_key_lock(false);
        e.play(plan(1, 0.0, Some(20.0), Some(120.0)));
        let t = e.enqueue(plan(2, 0.0, None, Some(117.0))).unwrap();
        assert_eq!(t.kind, TransitionKind::BeatMatched);
        // The fade: the 16 beats (8 s) before 20 s.
        assert!((t.fade_start - 12.0).abs() < 1e-9);
        let a = clicks(20.0, 120.0, 0);
        let b = clicks(60.0, 117.0, 1);
        let out = run(
            &mut e,
            &[(1, a), (2, b)],
            &mut Vec::new(),
            RATE as usize * 22,
        );

        let fade_from = 12 * RATE as usize;
        let fade_to = 20 * RATE as usize;
        // Compare where both are loud enough to find: the outgoing track is below the click threshold in the fade's
        // last quarter.
        let both = fade_from + 6 * RATE as usize;
        let beats_a = onsets(&out, 0, fade_from, both);
        let beats_b = onsets(&out, 1, fade_from, both);
        assert!(beats_a.len() >= 11, "{beats_a:?}");
        // Incoming beats sit on outgoing beats, within a millisecond, through the whole fade.
        for b in &beats_b {
            let nearest = beats_a.iter().map(|a| a.abs_diff(*b)).min().unwrap();
            assert!(
                nearest < RATE as usize / 1000,
                "incoming beat at {b} is {nearest} frames off"
            );
        }
        assert!(beats_b.len() >= 8, "{beats_b:?}");

        let events = e.drain_events();
        assert!(events.iter().any(|ev| matches!(ev, Event::FadeStarted { kind: TransitionKind::BeatMatched, frame, .. } if *frame == fade_from as u64)), "{events:?}");
        assert!(
            events.contains(&Event::Ended {
                id: 1,
                frame: fade_to as u64
            }),
            "{events:?}"
        );
        // After the fade, track 2 glides back to its own tempo.
        assert_eq!(e.current(), Some(2));
        assert!(e.tempo(2).unwrap() < 120.0 / 117.0);
    }

    #[test]
    fn the_glide_returns_to_the_track_tempo() {
        let mut e = Engine::new(
            RATE,
            TransitionOptions {
                glide_beats: 4,
                ..TransitionOptions::default()
            },
        );
        e.play(plan(1, 0.0, Some(10.0), Some(120.0)));
        e.enqueue(plan(2, 0.0, None, Some(117.0))).unwrap();
        let a = clicks(10.0, 120.0, 0);
        let b = clicks(40.0, 117.0, 1);
        run(
            &mut e,
            &[(1, a), (2, b)],
            &mut Vec::new(),
            RATE as usize * 14,
        );
        assert_eq!(e.current(), Some(2));
        assert!((e.tempo(2).unwrap() - 1.0).abs() < 1e-9, "{:?}", e.tempo(2));
    }

    #[test]
    fn equal_power_keeps_the_level() {
        for x in [0.0, 0.25, 0.5, 0.9, 1.0] {
            let (a, b) = equal_power(x);
            assert!((a * a + b * b - 1.0).abs() < 1e-6);
        }
    }

    #[test]
    fn a_crossfade_keeps_constant_power_on_steady_material() {
        let opts = TransitionOptions {
            crossfade_seconds: 1.0,
            ..TransitionOptions::GAPLESS
        };
        let mut e = Engine::new(RATE, opts);
        e.play(plan(1, 0.0, Some(2.0), None));
        let t = e.enqueue(plan(2, 0.0, None, None)).unwrap();
        assert_eq!(t.kind, TransitionKind::Crossfade);
        // Uncorrelated noise on both: the power of the sum stays near one through the fade.
        let noise = |seed: u32| -> Vec<f32> {
            let mut s = seed;
            (0..RATE as usize * 4)
                .flat_map(|_| {
                    s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let v = (s >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0;
                    [v, v]
                })
                .collect()
        };
        let out = run(
            &mut e,
            &[(1, noise(1)), (2, noise(2))],
            &mut Vec::new(),
            RATE as usize * 3,
        );
        let power = |from: usize, to: usize| -> f32 {
            out[from * CHANNELS..to * CHANNELS]
                .iter()
                .map(|x| x * x)
                .sum::<f32>()
                / ((to - from) * CHANNELS) as f32
        };
        let solo = power(0, RATE as usize / 2);
        let mid = power(RATE as usize * 3 / 2 - 2_400, RATE as usize * 3 / 2 + 2_400);
        assert!(
            (mid / solo - 1.0).abs() < 0.1,
            "solo {solo}, mid-fade {mid}"
        );
    }

    #[test]
    fn starving_is_reported_once_and_recovers() {
        let mut e = Engine::new(RATE, TransitionOptions::GAPLESS);
        e.play(plan(1, 0.0, None, None));
        e.push(1, &counting(4_000, 0.0)).unwrap();
        let mut out = vec![0.0; 8_192 * CHANNELS];
        e.render(&mut out);
        e.render(&mut out);
        let starved: Vec<_> = e
            .drain_events()
            .into_iter()
            .filter(|ev| matches!(ev, Event::Starved { .. }))
            .collect();
        assert_eq!(starved.len(), 1);
        e.push(1, &counting(40_000, 0.1)).unwrap();
        e.render(&mut out[..1_024 * CHANNELS]);
        assert!(out[..1_024 * CHANNELS].iter().any(|x| *x != 0.0));
    }

    #[test]
    fn seek_restarts_the_deck_and_replans() {
        let mut e = Engine::new(RATE, TransitionOptions::default());
        e.play(plan(1, 0.0, Some(60.0), Some(120.0)));
        e.enqueue(plan(2, 0.0, None, Some(120.0))).unwrap();
        let t = e.seek(30.0).unwrap().unwrap();
        assert!((e.position(1).unwrap() - 30.0).abs() < 1e-9);
        assert!((t.fade_start - 52.0).abs() < 1e-9);
        assert_eq!(e.loaded(), vec![1, 2]);
    }

    /// An engine two seconds into the 16-beat fade (12 s to 20 s) from track 1 into track 2.
    fn mid_fade() -> Engine {
        let mut e = Engine::new(RATE, TransitionOptions::default());
        e.play(plan(1, 0.0, Some(20.0), Some(120.0)));
        e.enqueue(plan(2, 0.0, Some(30.0), Some(117.0))).unwrap();
        run(
            &mut e,
            &[(1, clicks(20.0, 120.0, 0)), (2, clicks(40.0, 117.0, 1))],
            &mut Vec::new(),
            RATE as usize * 14,
        );
        e.drain_events();
        e
    }

    #[test]
    fn the_players_tempo_holds_across_a_hand_over() {
        let mut e = Engine::new(RATE, TransitionOptions::GAPLESS);
        e.play(plan(1, 0.0, Some(4.0), None));
        e.enqueue(plan(2, 0.0, None, None)).unwrap();
        // Set after the next track was queued: it plays at the new tempo as well.
        e.set_player_tempo(1.05);
        let pcm = [
            (1, counting(RATE as usize * 4, 0.0)),
            (2, counting(RATE as usize * 9, 0.0)),
        ];
        run(&mut e, &pcm, &mut Vec::new(), RATE as usize * 6);
        assert_eq!(e.current(), Some(2));
        // 6 s of output at 1.05 is 6.3 s of music: 4 s of track 1 and 2.3 s of track 2.
        assert!((e.position(2).unwrap() - 2.3).abs() < 0.05);
        assert!((e.tempo(2).unwrap() - 1.05).abs() < 1e-9);
    }

    #[test]
    fn beat_matching_works_on_top_of_the_players_tempo() {
        let mut e = Engine::new(RATE, TransitionOptions::default());
        e.set_player_tempo(1.07);
        e.play(plan(1, 0.0, Some(20.0), Some(120.0)));
        // 2.6% apart: with the player's 7% that would be past the 8% limit, but the player's tempo does not count.
        let t = e.enqueue(plan(2, 0.0, None, Some(117.0))).unwrap();
        assert_eq!(t.kind, TransitionKind::BeatMatched);
        assert!((t.in_tempo - 1.07 * 120.0 / 117.0).abs() < 1e-9);
        // Changed before the fade: the planned match follows.
        e.set_player_tempo(1.02);
        let mut fed = Vec::new();
        let pcm = [(1, clicks(20.0, 120.0, 0)), (2, clicks(60.0, 117.0, 1))];
        run(&mut e, &pcm, &mut fed, RATE as usize * 14);
        assert_eq!(e.loaded(), vec![1, 2]);
        assert!((e.tempo(1).unwrap() - 1.02).abs() < 1e-9);
        assert!((e.tempo(2).unwrap() - 1.02 * 120.0 / 117.0).abs() < 1e-9);
        // Changed during the fade: both stay matched, and the new track glides to it afterwards.
        e.set_player_tempo(0.98);
        run(&mut e, &pcm, &mut fed, RATE as usize);
        assert!((e.tempo(2).unwrap() - 1.02 * 120.0 / 117.0).abs() < 1e-9);
        run(&mut e, &pcm, &mut fed, RATE as usize * 27);
        assert_eq!(e.loaded(), vec![2]);
        assert!(
            (e.tempo(2).unwrap() - 0.98).abs() < 1e-9,
            "{:?}",
            e.tempo(2)
        );
    }

    #[test]
    fn the_players_eq_is_on_every_deck() {
        let mut e = Engine::new(RATE, TransitionOptions::GAPLESS);
        let kill = EqGains::from_db(-60.0, 0.0, 0.0);
        e.play(plan(1, 0.0, Some(4.0), None));
        e.enqueue(plan(2, 0.0, None, None)).unwrap();
        e.set_player_eq(kill);
        for id in [1, 2] {
            assert_eq!(e.slot_ref(id).unwrap().deck.eq(), kill);
        }
        e.play(plan(3, 0.0, None, None));
        assert_eq!(e.slot_ref(3).unwrap().deck.eq(), kill);
    }

    #[test]
    fn during_a_fade_the_incoming_track_is_the_current_one() {
        let e = mid_fade();
        assert_eq!(e.current(), Some(2));
        assert_eq!(e.loaded(), vec![1, 2]);
        assert!((e.position(2).unwrap() - 2.0).abs() < 0.1);
    }

    #[test]
    fn a_seek_during_a_fade_moves_the_incoming_track() {
        let mut e = mid_fade();
        assert_eq!(e.seek(25.0).unwrap(), None);
        assert_eq!(e.loaded(), vec![2]);
        assert!((e.position(2).unwrap() - 25.0).abs() < 1e-9);
        let events = e.drain_events();
        assert!(
            matches!(events[..], [Event::Ended { id: 1, .. }]),
            "{events:?}"
        );
        // It still glides home from the outgoing tempo.
        assert!(e.tempo(2).unwrap() > 1.0);
        e.render(&mut vec![0.0; RATE as usize * 20 * CHANNELS]);
        assert!((e.tempo(2).unwrap() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn set_end_during_a_fade_is_the_incoming_tracks() {
        let mut e = mid_fade();
        assert_eq!(e.set_end(Some(10.0)).unwrap(), None);
        assert_eq!(e.loaded(), vec![1, 2]);
        run(
            &mut e,
            &[(1, clicks(20.0, 120.0, 0)), (2, clicks(40.0, 117.0, 1))],
            &mut vec![(1, 20 * RATE as usize), (2, 0)],
            RATE as usize * 9,
        );
        let ended: Vec<_> = e
            .drain_events()
            .into_iter()
            .filter_map(|ev| match ev {
                Event::Ended { id, .. } => Some(id),
                _ => None,
            })
            .collect();
        assert_eq!(ended, vec![1, 2]);
    }

    #[test]
    fn set_end_moves_the_end_and_replans() {
        let mut e = Engine::new(RATE, TransitionOptions::default());
        e.play(plan(1, 0.0, Some(60.0), Some(120.0)));
        e.enqueue(plan(2, 0.0, None, Some(120.0))).unwrap();
        let t = e.set_end(Some(40.0)).unwrap().unwrap();
        // 16 beats at 120 BPM end on the last beat at or before 40 s.
        assert!((t.fade_start - 32.0).abs() < 1e-9, "{t:?}");
        assert_eq!(t.out_end, Some(40.0));
        e.clear_next().unwrap();
        assert_eq!(e.set_end(None).unwrap(), None);
    }

    #[test]
    fn a_late_enqueue_fades_from_a_beat_still_ahead() {
        let mut e = Engine::new(RATE, TransitionOptions::default());
        e.play(plan(1, 0.0, Some(20.0), Some(120.0)));
        let a = clicks(20.0, 120.0, 0);
        let mut fed = Vec::new();
        run(&mut e, &[(1, a.clone())], &mut fed, RATE as usize * 15);
        // At 15 s the 16-beat fade (from 12 s) has passed; 8 beats from 16 s still fit.
        let t = e.enqueue(plan(2, 0.0, None, Some(120.0))).unwrap();
        assert_eq!(t.kind, TransitionKind::BeatMatched);
        assert!((t.fade_start - 16.0).abs() < 1e-9, "{t:?}");
        run(
            &mut e,
            &[(1, a), (2, clicks(30.0, 120.0, 1))],
            &mut fed,
            RATE as usize * 6,
        );
        let events = e.drain_events();
        let fade = events.iter().find_map(|ev| match ev {
            Event::FadeStarted { frame, .. } => Some(*frame),
            _ => None,
        });
        assert_eq!(fade, Some(16 * u64::from(RATE)), "{events:?}");
    }

    #[test]
    fn key_lock_beat_match_from_44_1_khz_stays_within_the_stretch_tolerance() {
        // The default path: key lock on (WSOLA), tracks at 44.1 kHz into 48 kHz output. WSOLA may move a beat by up to
        // its search tolerance (256 frames at 44.1 kHz, 279 at 48 kHz) but never drifts.
        let track_rate = 44_100u32;
        let mut e = Engine::new(RATE, TransitionOptions::default());
        let p = |id, end, bpm| TrackPlan {
            id,
            sample_rate: track_rate,
            start: 0.0,
            end,
            grid: Beatgrid::new(bpm, 0.0),
        };
        e.play(p(1, Some(20.0), 124.0));
        let t = e.enqueue(p(2, None, 120.0)).unwrap();
        assert_eq!(t.kind, TransitionKind::BeatMatched);
        let click_track = |seconds: f64, bpm: f64, channel: usize| -> Vec<f32> {
            let frames = (seconds * f64::from(track_rate)) as usize;
            let mut pcm = vec![0.0; frames * CHANNELS];
            let beat = 60.0 / bpm * f64::from(track_rate);
            let mut n = 0.0;
            while (n * beat) as usize + 32 < frames {
                let at = (n * beat).round() as usize;
                for k in 0..32 {
                    pcm[(at + k) * CHANNELS + channel] = 0.9;
                }
                n += 1.0;
            }
            pcm
        };
        let a = click_track(20.0, 124.0, 0);
        let b = click_track(60.0, 120.0, 1);
        let mut fed: Vec<(TrackId, usize)> = Vec::new();
        let mut out = vec![0.0; RATE as usize * 21 * CHANNELS];
        for chunk in out.chunks_mut(256 * CHANNELS) {
            for (id, file) in [(1u64, &a), (2u64, &b)] {
                if e.wants(id).is_none() {
                    continue;
                }
                if !fed.iter().any(|(i, _)| *i == id) {
                    let start =
                        (e.position(id).unwrap_or(0.0) * f64::from(track_rate)).round() as usize;
                    fed.push((id, start));
                }
                let pos = &mut fed.iter_mut().find(|(i, _)| *i == id).unwrap().1;
                let take = e.wants(id).unwrap_or(0).min(file.len() / CHANNELS - *pos);
                e.push(id, &file[*pos * CHANNELS..(*pos + take) * CHANNELS])
                    .unwrap();
                *pos += take;
                if *pos == file.len() / CHANNELS {
                    e.end_input(id).unwrap();
                }
            }
            e.render(chunk);
        }
        let fade_from = (t.fade_start * f64::from(RATE)).round() as usize;
        // The fade's first three quarters, where both tracks are loud enough to find their clicks.
        let both = fade_from + (0.75 * 16.0 * 60.0 / 124.0 * f64::from(RATE)) as usize;
        let beats_a = onsets(&out, 0, fade_from, both);
        let beats_b = onsets(&out, 1, fade_from, both);
        assert!(
            beats_a.len() >= 8 && beats_b.len() >= 5,
            "{beats_a:?} {beats_b:?}"
        );
        for b in &beats_b {
            let nearest = beats_a.iter().map(|a| a.abs_diff(*b)).min().unwrap();
            assert!(
                nearest <= 300,
                "incoming beat at {b} is {nearest} frames off"
            );
        }
    }

    #[test]
    fn errors() {
        let mut e = Engine::new(RATE, TransitionOptions::default());
        assert_eq!(
            e.enqueue(plan(2, 0.0, None, None)),
            Err(EngineError::NothingPlaying)
        );
        e.play(plan(1, 0.0, None, None));
        assert_eq!(e.push(9, &[]), Err(EngineError::UnknownTrack(9)));
        assert_eq!(e.wants(9), None);
        assert_eq!(e.wants(1), Some(4 * RATE as usize));
    }

    #[test]
    fn pause_holds_everything() {
        let mut e = Engine::new(RATE, TransitionOptions::GAPLESS);
        e.play(plan(1, 0.0, None, None));
        e.push(1, &counting(48_000, 0.0)).unwrap();
        e.pause();
        let mut out = vec![1.0; 256 * CHANNELS];
        e.render(&mut out);
        assert!(out.iter().all(|x| *x == 0.0));
        assert_eq!(e.position(1), Some(0.0));
        assert_eq!(e.clock(), 0);
    }
}
