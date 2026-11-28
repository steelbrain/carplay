//! Turns pointer input (mouse, touchscreen fingers) into [`TouchEvent`]s with at most two
//! finger slots, the number of contacts CarPlay's touch HID report carries.

use crate::TouchEvent;
use crate::layout::Letterbox;

/// Number of simultaneous touches reported.
pub const MAX_FINGERS: usize = 2;

/// Identity of a pointer as seen by the windowing layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Pointer {
    /// The mouse, emulating one finger while the left button is held.
    Mouse,
    /// A touchscreen contact (SDL touch device id, finger id).
    Finger(i64, i64),
}

/// Tracks which pointers own which finger slot.
#[derive(Debug, Default)]
pub(crate) struct TouchTracker {
    slots: [Option<(Pointer, (u16, u16))>; MAX_FINGERS],
}

impl TouchTracker {
    /// A pointer went down at area coordinates `(x, y)`. Ignored when it lands in the black
    /// bars, when the pointer is already down, or when both slots are taken.
    pub(crate) fn down(
        &mut self,
        pointer: Pointer,
        layout: &Letterbox,
        x: f64,
        y: f64,
    ) -> Option<TouchEvent> {
        if self.slot_of(pointer).is_some() {
            return None;
        }
        let pos = layout.map(x, y)?;
        let slot = self.slots.iter().position(Option::is_none)?;
        self.slots[slot] = Some((pointer, pos));
        Some(event(slot, pos, true))
    }

    /// A pointer moved. Only reported for pointers that are down, and only when the mapped
    /// position changed. Positions outside the screen clamp to its edge.
    pub(crate) fn motion(
        &mut self,
        pointer: Pointer,
        layout: &Letterbox,
        x: f64,
        y: f64,
    ) -> Option<TouchEvent> {
        let slot = self.slot_of(pointer)?;
        let pos = layout.map_clamped(x, y);
        let entry = self.slots[slot].as_mut()?;
        if entry.1 == pos {
            return None;
        }
        entry.1 = pos;
        Some(event(slot, pos, true))
    }

    /// A pointer was released; frees its slot.
    pub(crate) fn up(
        &mut self,
        pointer: Pointer,
        layout: &Letterbox,
        x: f64,
        y: f64,
    ) -> Option<TouchEvent> {
        let slot = self.slot_of(pointer)?;
        self.slots[slot] = None;
        Some(event(slot, layout.map_clamped(x, y), false))
    }

    /// Releases every active touch at its last position (focus loss, video reset).
    pub(crate) fn release_all(&mut self) -> Vec<TouchEvent> {
        let mut released = Vec::new();
        for (slot, entry) in self.slots.iter_mut().enumerate() {
            if let Some((_, pos)) = entry.take() {
                released.push(event(slot, pos, false));
            }
        }
        released
    }

    fn slot_of(&self, pointer: Pointer) -> Option<usize> {
        self.slots
            .iter()
            .position(|entry| entry.is_some_and(|(p, _)| p == pointer))
    }
}

fn event(slot: usize, (x, y): (u16, u16), down: bool) -> TouchEvent {
    TouchEvent {
        finger: u8::try_from(slot).unwrap_or(u8::MAX),
        x,
        y,
        down,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> Letterbox {
        // 800x480 in a 1000x480 window: 100 px bars left and right.
        Letterbox::fit(800, 480, 1000, 480).unwrap()
    }

    #[allow(clippy::unnecessary_wraps)]
    fn touch(finger: u8, x: u16, y: u16, down: bool) -> Option<TouchEvent> {
        Some(TouchEvent { finger, x, y, down })
    }

    #[test]
    fn mouse_drag() {
        let lb = layout();
        let mut t = TouchTracker::default();
        assert_eq!(t.motion(Pointer::Mouse, &lb, 500.0, 100.0), None);
        assert_eq!(
            t.down(Pointer::Mouse, &lb, 100.0, 10.0),
            touch(0, 0, 10, true)
        );
        assert_eq!(t.down(Pointer::Mouse, &lb, 120.0, 10.0), None);
        assert_eq!(
            t.motion(Pointer::Mouse, &lb, 500.0, 240.0),
            touch(0, 400, 240, true)
        );
        assert_eq!(t.motion(Pointer::Mouse, &lb, 500.0, 240.0), None);
        // Dragged into the bar and released there: clamped to the edge.
        assert_eq!(
            t.up(Pointer::Mouse, &lb, 20.0, 240.0),
            touch(0, 0, 240, false)
        );
        assert_eq!(t.up(Pointer::Mouse, &lb, 20.0, 240.0), None);
    }

    #[test]
    fn press_in_bars_is_ignored() {
        let lb = layout();
        let mut t = TouchTracker::default();
        assert_eq!(t.down(Pointer::Mouse, &lb, 50.0, 50.0), None);
        assert_eq!(t.motion(Pointer::Mouse, &lb, 500.0, 50.0), None);
        assert_eq!(t.up(Pointer::Mouse, &lb, 500.0, 50.0), None);
    }

    #[test]
    fn two_fingers_and_a_third() {
        let lb = layout();
        let mut t = TouchTracker::default();
        let a = Pointer::Finger(1, 10);
        let b = Pointer::Finger(1, 11);
        let c = Pointer::Finger(1, 12);
        assert_eq!(t.down(a, &lb, 200.0, 100.0), touch(0, 100, 100, true));
        assert_eq!(t.down(b, &lb, 300.0, 200.0), touch(1, 200, 200, true));
        assert_eq!(t.down(c, &lb, 400.0, 300.0), None);
        assert_eq!(t.motion(c, &lb, 410.0, 300.0), None);
        assert_eq!(t.up(a, &lb, 200.0, 100.0), touch(0, 100, 100, false));
        // The freed slot is reused by the next new contact.
        assert_eq!(t.down(c, &lb, 400.0, 300.0), touch(0, 300, 300, true));
        assert_eq!(t.motion(b, &lb, 310.0, 210.0), touch(1, 210, 210, true));
        let mut released = t.release_all();
        released.sort_by_key(|e| e.finger);
        assert_eq!(
            released,
            vec![
                TouchEvent {
                    finger: 0,
                    x: 300,
                    y: 300,
                    down: false
                },
                TouchEvent {
                    finger: 1,
                    x: 210,
                    y: 210,
                    down: false
                },
            ]
        );
        assert_eq!(t.release_all(), Vec::new());
    }
}
