//! Which key events make a Win+ hotkey, in any press order (owner, 2026-12-11: "all keys pressed
//! at once" often lands S before Shift or Win).
//!
//! - Modifiers first, then the key: fires on the key, as before.
//! - The key with Win down but another modifier missing: the key is held back for `HOLD_MS`, or
//!   Windows would act on it (Win+S opens Search). If the modifier does not follow, the key is
//!   sent on, so Win+S still works.
//! - The key before Win: it has already reached the app (holding back every S would delay all
//!   typing), and the hotkey fires when the last modifier lands within `LATE_MS`.
//!
//! No Windows calls here: `hook.rs` carries out what `Chord` decides.

/// Hotkey modifier bits, as RegisterHotKey has them.
pub const ALT: u32 = 1;
pub const CONTROL: u32 = 2;
pub const SHIFT: u32 = 4;
pub const WIN: u32 = 8;

/// The key may land this long before the last modifier.
const LATE_MS: u32 = 250;
/// How long a key is held back while a modifier is missing: the same, so every order has as long.
pub const HOLD_MS: u32 = LATE_MS;
/// Auto-repeat starts within this; a later press is a new one (a key-up can be lost, for example
/// behind a UAC prompt).
const REPEAT_MS: u32 = 1500;

#[derive(Clone, Copy)]
pub struct Entry {
    pub id: i32,
    pub mods: u32,
    pub vk: u32,
}

/// What to do with one key event.
#[derive(Default, PartialEq, Debug)]
pub struct Verdict {
    /// Keep the event from Windows and the apps.
    pub swallow: bool,
    /// Run this hotkey.
    pub fire: Option<i32>,
    /// Send these (key, down) in order, in place of what was held back.
    pub send: Vec<(u32, bool)>,
    /// A key was just held back: call `expire` after `HOLD_MS`.
    pub wait: bool,
}

struct Pressed {
    vk: u32,
    first: u32,
    last: u32,
}

#[derive(Default)]
pub struct Chord {
    /// A hotkey's key that the apps have seen go down, without all its modifiers. Its release
    /// must reach them too, or the key sticks.
    early: Option<Pressed>,
    /// A hotkey's key that is held back, and when it went down.
    held: Option<(u32, u32)>,
    /// The key that fired, until it is released: (vk, was it kept from the apps, last seen).
    fired: Option<(u32, bool, u32)>,
}

/// The modifier bit of a virtual key, 0 for other keys.
pub fn modifier(vk: u32) -> u32 {
    match vk {
        0x12 | 0xA4 | 0xA5 => ALT,
        0x11 | 0xA2 | 0xA3 => CONTROL,
        0x10 | 0xA0 | 0xA1 => SHIFT,
        0x5B | 0x5C => WIN,
        _ => 0,
    }
}

impl Chord {
    pub const fn new() -> Chord {
        Chord {
            early: None,
            held: None,
            fired: None,
        }
    }

    /// One real key event. `mods`: the modifiers held before it. `time` in milliseconds.
    pub fn key(&mut self, entries: &[Entry], vk: u32, down: bool, mods: u32, time: u32) -> Verdict {
        let mut v = Verdict::default();
        let bit = modifier(vk);
        if bit != 0 {
            if down {
                self.modifier_down(entries, vk, bit, mods, time, &mut v);
            } else if bit == WIN {
                // Win let go while the key waits: the app gets Win+key after all.
                if let Some((key, _)) = self.held.take() {
                    v.swallow = true;
                    v.send = vec![(key, true), (vk, false)];
                }
            }
        } else if down {
            self.key_down(entries, vk, mods, time, &mut v);
        } else {
            self.key_up(vk, &mut v);
        }
        v
    }

    /// The wait is over: send on the key that was held back.
    pub fn expire(&mut self) -> Option<u32> {
        let (vk, at) = self.held.take()?;
        self.early = Some(Pressed {
            vk,
            first: at,
            last: at,
        });
        Some(vk)
    }

    fn fire(&mut self, e: &Entry, kept: bool, time: u32, v: &mut Verdict) {
        self.early = None;
        self.held = None;
        self.fired = Some((e.vk, kept, time));
        v.fire = Some(e.id);
    }

    fn modifier_down(
        &mut self,
        entries: &[Entry],
        vk: u32,
        bit: u32,
        mods: u32,
        time: u32,
        v: &mut Verdict,
    ) {
        if mods & bit != 0 {
            return; // auto-repeat
        }
        let now = mods | bit;
        if let Some((key, _)) = self.held {
            if let Some(e) = entries.iter().find(|e| e.vk == key && e.mods == now) {
                self.fire(e, true, time, v);
            } else if !entries.iter().any(|e| e.vk == key && now & !e.mods == 0) {
                // A modifier no hotkey wants: send both on, in the order they came.
                self.held = None;
                v.swallow = true;
                v.send = vec![(key, true), (vk, true)];
            }
        } else if let Some(p) = &self.early {
            if time.wrapping_sub(p.first) <= LATE_MS {
                if let Some(e) = entries.iter().find(|e| e.vk == p.vk && e.mods == now) {
                    self.fire(e, false, time, v);
                }
            }
        }
    }

    fn key_down(&mut self, entries: &[Entry], vk: u32, mods: u32, time: u32, v: &mut Verdict) {
        if let Some((key, _, last)) = &mut self.fired {
            if *key == vk && time.wrapping_sub(*last) < REPEAT_MS {
                *last = time;
                v.swallow = true;
                return;
            }
        }
        if let Some(p) = &mut self.early {
            if p.vk == vk && time.wrapping_sub(p.last) < REPEAT_MS {
                p.last = time;
                return; // auto-repeat of a key the apps already have
            }
        }
        if let Some((key, _)) = self.held {
            v.swallow = true;
            if key != vk {
                self.held = None;
                v.send = vec![(key, true), (vk, true)];
            }
            return;
        }
        let ours = || entries.iter().filter(move |e| e.vk == vk);
        if let Some(e) = ours().find(|e| e.mods == mods) {
            self.fire(e, true, time, v);
            v.swallow = true;
        } else if mods & WIN != 0 && ours().any(|e| e.mods & WIN != 0 && mods & !e.mods == 0) {
            self.early = None;
            self.held = Some((vk, time));
            v.swallow = true;
            v.wait = true;
        } else if ours().any(|e| mods & !e.mods == 0) {
            self.early = Some(Pressed {
                vk,
                first: time,
                last: time,
            });
        } else {
            self.early = None; // another key: this is typing, not a hotkey
        }
    }

    fn key_up(&mut self, vk: u32, v: &mut Verdict) {
        if self.held.is_some_and(|(key, _)| key == vk) {
            // Tapped and released within the wait.
            self.held = None;
            v.swallow = true;
            v.send = vec![(vk, true), (vk, false)];
        }
        if self.early.as_ref().is_some_and(|p| p.vk == vk) {
            self.early = None;
        }
        if let Some((key, kept, _)) = self.fired {
            if key == vk {
                self.fired = None;
                v.swallow = kept;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u32 = b'S' as u32;
    const LWIN: u32 = 0x5B;
    const LSHIFT: u32 = 0xA0;
    const LCTRL: u32 = 0xA2;
    const SNIP: [Entry; 1] = [Entry {
        id: 1,
        mods: WIN | SHIFT,
        vk: S,
    }];

    /// A keyboard that remembers which modifiers are down, like Windows does.
    #[derive(Default)]
    struct Board {
        chord: Chord,
        mods: u32,
        time: u32,
        fired: u32,
    }

    impl Board {
        fn event(&mut self, vk: u32, down: bool, after: u32) -> Verdict {
            self.time += after;
            let v = self.chord.key(&SNIP, vk, down, self.mods, self.time);
            if down {
                self.mods |= modifier(vk);
            } else {
                self.mods &= !modifier(vk);
            }
            self.fired += v.fire.is_some() as u32;
            v
        }
        fn down(&mut self, vk: u32) -> Verdict {
            self.event(vk, true, 20)
        }
        fn up(&mut self, vk: u32) -> Verdict {
            self.event(vk, false, 20)
        }
    }

    #[test]
    fn every_press_order_fires_once() {
        for order in [
            [LWIN, LSHIFT, S],
            [LSHIFT, LWIN, S],
            [LWIN, S, LSHIFT],
            [S, LWIN, LSHIFT],
            [LSHIFT, S, LWIN],
            [S, LSHIFT, LWIN],
        ] {
            let mut b = Board::default();
            for vk in order {
                b.down(vk);
            }
            // Auto-repeat of the key must not fire again (it would close the overlay).
            b.event(S, true, 500);
            b.event(S, true, 30);
            for vk in order {
                b.up(vk);
            }
            assert_eq!(b.fired, 1, "{order:?}");
        }
    }

    #[test]
    fn it_fires_again_the_next_time() {
        let mut b = Board::default();
        for _ in 0..3 {
            for vk in [LWIN, S, LSHIFT] {
                b.down(vk);
            }
            for vk in [S, LSHIFT, LWIN] {
                b.up(vk);
            }
        }
        assert_eq!(b.fired, 3);
    }

    #[test]
    fn win_s_is_still_windows_search() {
        // Tapped: sent on when S is released.
        let mut b = Board::default();
        b.down(LWIN);
        let v = b.down(S);
        assert!(v.swallow && v.wait);
        assert_eq!(b.up(S).send, [(S, true), (S, false)]);
        // Held: sent on when the wait ends; its release then passes.
        let mut b = Board::default();
        b.down(LWIN);
        b.down(S);
        assert_eq!(b.chord.expire(), Some(S));
        assert!(!b.up(S).swallow);
        // Win released first.
        let mut b = Board::default();
        b.down(LWIN);
        b.down(S);
        assert_eq!(b.up(LWIN).send, [(S, true), (LWIN, false)]);
        assert_eq!(b.fired, 0);
    }

    /// Whatever the apps saw go down, they must also see come up.
    #[test]
    fn a_delivered_key_does_not_stick() {
        // S sent on after the wait, then Shift, then auto-repeat.
        let mut b = Board::default();
        b.down(LWIN);
        b.down(S);
        assert_eq!(b.chord.expire(), Some(S));
        b.event(LSHIFT, true, HOLD_MS + 1);
        b.event(S, true, 200);
        assert!(!b.up(S).swallow);
        assert_eq!(b.fired, 0);
        // S typed first, held with Win into auto-repeat, then Shift.
        let mut b = Board::default();
        b.down(S);
        b.down(LWIN);
        b.event(S, true, 500);
        b.down(LSHIFT);
        assert!(!b.up(S).swallow);
        assert_eq!(b.fired, 0);
    }

    #[test]
    fn other_keys_keep_their_order() {
        let mut b = Board::default();
        b.down(LWIN);
        b.down(S);
        assert_eq!(b.down(LCTRL).send, [(S, true), (LCTRL, true)]);
        let mut b = Board::default();
        b.down(LWIN);
        b.down(S);
        assert_eq!(b.down(b'E' as u32).send, [(S, true), (b'E' as u32, true)]);
        assert_eq!(b.fired, 0);
    }

    #[test]
    fn typing_is_left_alone() {
        let mut b = Board::default();
        // A capital S.
        for (vk, down) in [(LSHIFT, true), (S, true), (S, false), (LSHIFT, false)] {
            assert_eq!(b.event(vk, down, 20), Verdict::default());
        }
        // S released before Win and Shift go down.
        b.down(S);
        b.up(S);
        b.down(LWIN);
        b.down(LSHIFT);
        assert_eq!(b.fired, 0);
    }

    #[test]
    fn a_key_held_for_long_is_no_hotkey() {
        // Walking backwards in a game, then Shift and Win much later.
        let mut b = Board::default();
        b.down(S);
        b.event(S, true, 500);
        b.event(S, true, 30);
        b.down(LSHIFT);
        b.down(LWIN);
        assert_eq!(b.fired, 0);
    }
}
