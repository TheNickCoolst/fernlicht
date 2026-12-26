//! The host's mouse pointer, drawn by this side.
//!
//! It follows the mouse without any delay, which a pointer in the picture cannot do.

use std::collections::BTreeMap;
use std::sync::Arc;

use sr_core::CursorShape;
use sr_proto::control::{self, PointerShape};
use sr_proto::cursor::unpack_pixels;

/// Shapes to remember. The host names none but its last 64.
const KEPT: usize = 80;

/// How to draw the host's pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pointer {
    /// What it looks like; `None` while it is hidden.
    pub shape: Option<Arc<CursorShape>>,
    /// Where it is in the picture (0..=65535), if not at this side's own mouse.
    pub at: Option<(u16, u16)>,
    /// Size of the host's display. The shape is so many of its pixels large.
    pub display: (u16, u16),
}

/// Follows what a host says about its pointer.
#[derive(Default)]
pub(crate) struct Pointers {
    /// Whether it leaves the pointer to this side at all.
    apart: bool,
    latest: Option<control::Pointer>,
    shapes: BTreeMap<u32, Shape>,
}

enum Shape {
    /// The parts that are here.
    Coming(Vec<Option<Vec<u8>>>),
    Here(Arc<CursorShape>),
    /// The host sent nonsense.
    Broken,
}

impl Pointers {
    /// The host's pictures come without the pointer from now on, or with it.
    pub fn set_apart(&mut self, apart: bool) {
        self.apart = apart;
    }

    /// The host's pointer has changed. Returns whether that is news.
    pub fn changed(&mut self, pointer: control::Pointer) -> bool {
        let newer = |old: control::Pointer| (pointer.number.wrapping_sub(old.number) as i32) > 0;
        if !self.latest.is_none_or(newer) {
            return false;
        }
        self.latest = Some(pointer);
        true
    }

    /// A part of a shape. Returns whether the pointer has it and it is complete now.
    pub fn shape(&mut self, part: PointerShape) -> bool {
        let parts = usize::from(part.parts);
        let shape = self.shapes.entry(part.shape);
        let shape = shape.or_insert_with(|| Shape::Coming(vec![None; parts]));
        let Shape::Coming(here) = shape else {
            return false;
        };
        let Some(place) = here.get_mut(usize::from(part.part)) else {
            return false;
        };
        *place = Some(part.data);
        let Some(data) = here.iter().cloned().collect::<Option<Vec<_>>>() else {
            return false;
        };
        let pixels = usize::from(part.width) * usize::from(part.height);
        *shape = match unpack_pixels(&data.concat(), pixels) {
            Ok(rgba) => Shape::Here(Arc::new(CursorShape {
                width: part.width,
                height: part.height,
                hotspot_x: part.hot_x,
                hotspot_y: part.hot_y,
                rgba: rgba.into(),
            })),
            Err(e) => {
                log::warn!("a mouse pointer that cannot be shown: {e}");
                Shape::Broken
            }
        };
        while self.shapes.len() > KEPT {
            self.shapes.pop_first();
        }
        self.latest
            .is_some_and(|pointer| pointer.shape == part.shape)
    }

    /// How to draw it now. `None` if that is not known yet: leave it as it is.
    /// `Some(None)` if the host does it.
    pub fn look(&self) -> Option<Option<Pointer>> {
        if !self.apart {
            return Some(None);
        }
        let pointer = self.latest?;
        let shape = match (pointer.shape, self.shapes.get(&pointer.shape)) {
            (0, _) => None,
            (_, Some(Shape::Here(shape))) => Some(Arc::clone(shape)),
            _ => return None,
        };
        Some(Some(Pointer {
            shape,
            at: pointer.at,
            display: pointer.display,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sr_proto::cursor::pack_pixels;

    fn pointer(number: u32, shape: u32) -> control::Pointer {
        control::Pointer {
            number,
            shape,
            at: None,
            display: (1920, 1080),
        }
    }

    /// The messages about a shape whose pixels all differ, in three parts.
    fn parts(shape: u32) -> Vec<PointerShape> {
        let rgba: Vec<u8> = (shape..shape + 64).flat_map(u32::to_le_bytes).collect();
        let packed = pack_pixels(&rgba);
        let part = |(part, data): (usize, &[u8])| PointerShape {
            shape,
            width: 16,
            height: 4,
            hot_x: 15,
            hot_y: 1,
            part: part as u16,
            parts: 3,
            data: data.to_vec(),
        };
        packed.chunks(100).enumerate().map(part).collect()
    }

    #[test]
    fn messages_may_arrive_in_any_order() {
        let mut pointers = Pointers::default();
        assert_eq!(pointers.look(), Some(None), "it is in the picture");
        pointers.set_apart(true);
        assert_eq!(pointers.look(), None, "nothing is known yet");
        assert!(pointers.changed(pointer(u32::MAX, 0)));
        assert_eq!(pointers.look().unwrap().unwrap().shape, None, "hidden");

        assert!(pointers.changed(pointer(1, 7)), "counted on past the end");
        assert!(!pointers.changed(pointer(0, 0)), "overtaken");
        assert!(!pointers.changed(pointer(1, 7)), "sent twice");
        let [first, second, third]: [PointerShape; 3] = parts(7).try_into().unwrap();
        assert!(!pointers.shape(third));
        assert!(!pointers.shape(first.clone()));
        assert!(!pointers.shape(first.clone()));
        assert_eq!(pointers.look(), None);
        assert!(pointers.shape(second));
        assert!(!pointers.shape(first), "known already");
        let shape = pointers.look().unwrap().unwrap().shape.unwrap();
        assert_eq!(
            (shape.width, shape.height, shape.hotspot_x, shape.hotspot_y),
            (16, 4, 15, 1)
        );
        assert_eq!(shape.rgba[4..8], 8u32.to_le_bytes());

        // A shape for later changes nothing now.
        assert!(parts(9).into_iter().all(|part| !pointers.shape(part)));
        assert_eq!(pointers.look().unwrap().unwrap().shape, Some(shape));
        pointers.set_apart(false);
        assert_eq!(pointers.look(), Some(None));
    }

    #[test]
    fn nonsense_does_no_harm() {
        let mut pointers = Pointers::default();
        pointers.set_apart(true);
        pointers.changed(pointer(1, 3));
        let mut parts = parts(3);
        parts[1].data.pop();
        parts.push(PointerShape {
            part: 8,
            parts: 9,
            ..parts[0].clone()
        });
        for part in parts {
            pointers.shape(part);
        }
        assert_eq!(pointers.look(), None);
    }

    #[test]
    fn old_shapes_are_forgotten() {
        let mut pointers = Pointers::default();
        pointers.set_apart(true);
        for shape in 1..=100 {
            for part in parts(shape) {
                pointers.shape(part);
            }
        }
        assert_eq!(pointers.shapes.len(), KEPT);
        pointers.changed(pointer(1, 100 - 63));
        assert!(pointers.look().is_some());
    }
}
