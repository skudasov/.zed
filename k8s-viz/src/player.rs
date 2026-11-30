#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    /// pinned to now, showing events as they arrive
    Live,
    /// moving through the past at real speed
    Playing,
    Stopped,
}

/// Where on the timeline we're looking. Times are unix ms.
pub struct Player {
    pub cursor: f64,
    pub mode: Mode,
    span: (u64, u64),
}

impl Default for Player {
    fn default() -> Self {
        Player { cursor: 0.0, mode: Mode::Live, span: (0, 0) }
    }
}

impl Player {
    /// Stopped at `t`; replay uses this to open on the first recorded line instead of the end.
    pub fn at(t: u64) -> Self {
        Player { cursor: t as f64, mode: Mode::Stopped, span: (0, 0) }
    }

    /// Advances by `dt_ms` of real time. `span` is first line .. now.
    pub fn tick(&mut self, dt_ms: f64, span: (u64, u64)) {
        self.span = span;
        if self.mode == Mode::Playing {
            self.cursor += dt_ms;
        }
        if self.mode == Mode::Live || self.cursor >= span.1 as f64 {
            // following now
            self.mode = Mode::Live;
            self.cursor = span.1 as f64;
        }
        self.cursor = self.cursor.max(span.0 as f64);
    }

    pub fn now(&self) -> u64 {
        self.cursor as u64
    }

    /// Jumps to `frac` (0..=1) of the span and stops there.
    pub fn seek_frac(&mut self, frac: f32) {
        let (s, e) = self.span;
        self.seek(s as f64 + (e - s) as f64 * frac.clamp(0.0, 1.0) as f64);
    }

    /// Jumps to `t` and stops there.
    pub fn seek(&mut self, t: f64) {
        self.cursor = t.clamp(self.span.0 as f64, self.span.1 as f64);
        self.mode = Mode::Stopped;
    }

    pub fn toggle(&mut self) {
        self.mode = if self.mode == Mode::Stopped { Mode::Playing } else { Mode::Stopped };
    }

    /// Starts playing from the cursor; pressing play at the end replays from the start.
    pub fn play(&mut self) {
        if self.cursor >= self.span.1 as f64 {
            self.cursor = self.span.0 as f64;
        }
        self.mode = Mode::Playing;
    }

    pub fn go_live(&mut self) {
        self.mode = Mode::Live;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_opens_stopped_at_the_first_line() {
        let p = Player::at(1234);
        assert_eq!((p.now(), p.mode), (1234, Mode::Stopped));
    }

    #[test]
    fn play_restarts_at_the_end() {
        let mut p = Player::at(1000);
        p.tick(0.0, (1000, 2000));
        p.play();
        assert_eq!(p.mode, Mode::Playing);
        p.tick(2000.0, (1000, 2000));
        assert_eq!(p.mode, Mode::Live);
        p.play();
        assert_eq!((p.now(), p.mode), (1000, Mode::Playing));
    }

    #[test]
    fn follows_live_until_stopped_then_plays_back_and_catches_up() {
        let mut p = Player::default();
        p.tick(16.0, (1000, 9000));
        assert_eq!(p.now(), 9000, "live by default");
        p.toggle();
        p.tick(500.0, (1000, 9500));
        assert_eq!((p.now(), p.mode), (9000, Mode::Stopped), "stopped stays put");
        p.seek_frac(0.0);
        assert_eq!(p.now(), 1000);
        p.seek(5000.0);
        p.toggle();
        p.tick(1000.0, (1000, 10_000));
        assert_eq!(p.now(), 6000, "plays at real speed");
        p.tick(10_000.0, (1000, 10_100));
        assert!(p.mode == Mode::Live && p.now() == 10_100, "caught up with now, follows live again");
    }
}
