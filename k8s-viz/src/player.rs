/// Where on the timeline we're looking. Times are unix ms.
pub struct Player {
    pub cursor: f64,
    pub playing: bool,
    /// pinned to now, showing events as they arrive
    pub live: bool,
    span: (u64, u64),
}

impl Default for Player {
    fn default() -> Self {
        Player { cursor: 0.0, playing: true, live: true, span: (0, 0) }
    }
}

impl Player {
    /// Advances by `dt_ms` of real time. `span` is first line .. now.
    pub fn tick(&mut self, dt_ms: f64, span: (u64, u64)) {
        self.span = span;
        if self.playing && !self.live {
            self.cursor += dt_ms;
        }
        if self.live || self.cursor >= span.1 as f64 {
            // following now
            self.live = true;
            self.playing = true;
            self.cursor = span.1 as f64;
        }
        self.cursor = self.cursor.max(span.0 as f64);
    }

    pub fn now(&self) -> u64 {
        self.cursor as u64
    }

    pub fn span(&self) -> (u64, u64) {
        self.span
    }

    /// Jumps to `frac` (0..=1) of the span and stops there.
    pub fn seek_frac(&mut self, frac: f32) {
        let (s, e) = self.span;
        self.seek(s as f64 + (e - s) as f64 * frac.clamp(0.0, 1.0) as f64);
    }

    /// Jumps to `t` and stops there.
    pub fn seek(&mut self, t: f64) {
        self.cursor = t.clamp(self.span.0 as f64, self.span.1 as f64);
        self.live = false;
        self.playing = false;
    }

    pub fn toggle(&mut self) {
        if self.live {
            self.live = false;
            self.playing = false;
        } else {
            self.playing = !self.playing;
        }
    }

    pub fn go_live(&mut self) {
        self.live = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_live_until_stopped_then_plays_back_and_catches_up() {
        let mut p = Player::default();
        p.tick(16.0, (1000, 9000));
        assert_eq!(p.now(), 9000, "live by default");
        p.toggle();
        p.tick(500.0, (1000, 9500));
        assert_eq!((p.now(), p.live), (9000, false), "stopped stays put");
        p.seek_frac(0.0);
        assert_eq!(p.now(), 1000);
        p.seek(5000.0);
        p.toggle();
        p.tick(1000.0, (1000, 10_000));
        assert_eq!(p.now(), 6000, "plays at real speed");
        p.tick(10_000.0, (1000, 10_100));
        assert!(p.live && p.now() == 10_100, "caught up with now, follows live again");
    }
}
