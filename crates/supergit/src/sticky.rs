//! Headers that stay in sight. GPUI has no `position: sticky`: a header
//! the content has scrolled past is drawn again over the scroll area's top
//! edge, pushed up by the next one as it arrives.

use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::rc::Rc;

use gpui_kit::component::diff::DiffFile;
use gpui_kit::{
    AnyElement, App, Bounds, DispatchPhase, Element, ElementId, GlobalElementId, HitboxBehavior,
    InspectorElementId, IntoElement, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, ScrollEvent, ScrollHandle, Style, Styled as _, Window, canvas, point, px,
    relative,
};

/// The child of the scroll area `handle` tracks whose top the area's top
/// edge has scrolled past, and how far up its pinned header (`header`
/// tall) is pushed by the child after it: zero until the child's bottom
/// comes within a header of that edge. `None` while a child's own top is
/// at the edge or below it: its header shows where it is.
///
/// From the last layout and the current offset: exact while only the
/// offset changed since (scrolling), else a frame late (`keep_up`).
pub fn pinned_child(handle: &ScrollHandle, header: Pixels) -> Option<(usize, Pixels)> {
    let offset = handle.offset().y;
    if offset >= Pixels::ZERO {
        return None;
    }
    // The edge in the children's coordinates, which ignore the offset.
    let edge = handle.bounds().top() - offset;
    let ix = handle.top_item();
    let child = handle.bounds_for_item(ix)?;
    let shift = (child.bottom() - edge - header).min(Pixels::ZERO);
    (child.top() < edge && shift > -header).then_some((ix, shift))
}

/// An empty element to put after the scroll area: once the area has been
/// laid out, it draws the view again if the header pinned at render time
/// (`pinned`) is not the one the new layout pins: a project folded, a
/// worktree added. Scrolling alone renders the view anyway.
pub fn keep_up(
    handle: &ScrollHandle,
    header: Pixels,
    pinned: Option<(usize, Pixels)>,
) -> impl IntoElement {
    let handle = handle.clone();
    canvas(
        move |_, window: &mut Window, _| {
            if pinned_child(&handle, header) != pinned {
                window.request_animation_frame();
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_0()
}

/// Where a file's header is, relative to the diff's top edge (its first
/// row's top; down is positive): exactly there, or that far down at most
/// or at least.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mark {
    Exact(Pixels),
    AtMost(Pixels),
    AtLeast(Pixels),
}

impl Mark {
    fn moved(self, by: Pixels) -> Self {
        match self {
            Mark::Exact(y) => Mark::Exact(y + by),
            Mark::AtMost(y) => Mark::AtMost(y + by),
            Mark::AtLeast(y) => Mark::AtLeast(y + by),
        }
    }

    /// The header is above the edge (or on it) for certain.
    fn above(self) -> bool {
        match self {
            Mark::Exact(y) | Mark::AtMost(y) => y <= Pixels::ZERO,
            Mark::AtLeast(_) => false,
        }
    }

    /// The header is below the edge for certain.
    fn below(self) -> bool {
        match self {
            Mark::Exact(y) | Mark::AtLeast(y) => y > Pixels::ZERO,
            Mark::AtMost(_) => false,
        }
    }
}

/// The places of consecutive files' headers, from `first`, as the last
/// frame with headers on screen left them.
#[derive(Clone, Debug, PartialEq)]
struct Marks {
    first: usize,
    marks: Vec<Mark>,
}

impl Marks {
    /// The headers on screen (file, top relative to the edge; in file
    /// order), and around them what their absence says: the header before
    /// the first lies above the edge, the one after the last under the
    /// viewport's bottom (`view` down), each at least a header (`header`
    /// tall at least) away from its neighbour.
    fn seen(seen: &[(usize, Pixels)], header: Pixels, view: Pixels, files: usize) -> Option<Self> {
        let (&(first, first_top), &(last, last_top)) = (seen.first()?, seen.last()?);
        let before = (first > 0).then(|| Mark::AtMost((-header).min(first_top - header)));
        let after = (last + 1 < files).then(|| Mark::AtLeast(view.max(last_top + header)));
        Some(Self {
            first: first - usize::from(before.is_some()),
            marks: before
                .into_iter()
                .chain(seen.iter().map(|(_, top)| Mark::Exact(*top)))
                .chain(after)
                .collect(),
        })
    }

    /// Code brought a line of `file` to the top, no header in sight: the
    /// file's header is above the edge, the next one's under the bottom.
    fn jump(file: usize, header: Pixels, view: Pixels, files: usize) -> Self {
        Self {
            first: file,
            marks: std::iter::once(Mark::AtMost(-header))
                .chain((file + 1 < files).then_some(Mark::AtLeast(view)))
                .collect(),
        }
    }

    /// The file at the top once the rows have moved `by` (down positive)
    /// with no header in sight: the last one whose header is above the
    /// edge for certain, when the next one's is below it for certain.
    fn file_at_top(&self, by: Pixels, files: usize) -> Option<usize> {
        let marks: Vec<Mark> = self.marks.iter().map(|mark| mark.moved(by)).collect();
        let ix = marks.iter().rposition(|mark| mark.above())?;
        let file = self.first + ix;
        match marks.get(ix + 1) {
            Some(next) => next.below().then_some(file),
            None => (file + 1 >= files).then_some(file),
        }
    }
}

/// The file headers of a line diff (gpui-component's `Diff`), to pin the
/// header of the file at its top. The diff keeps its list and its scroll
/// to itself, so each header carries a probe (`probe`, in its prefix slot)
/// that records where the header is as it is drawn, and `pin` works out
/// the file at the top from the headers on screen.
///
/// With no header on screen (inside a long file) the last frame with
/// headers says where they were, and the wheel turns since (which the
/// diff's list applies as they come) where they are now. Whatever else
/// moves the diff far (its scrollbar, keys, a selection dragged past its
/// edge, other files) leaves the file unknown until a header shows: no
/// pinned header rather than a wrong one. A jump from code to a line
/// names its file (`jumped_to`).
#[derive(Default)]
pub struct DiffPin {
    /// This frame's headers: file index and vertical center.
    seen: RefCell<Vec<(usize, Pixels)>>,
    /// The file pinned last.
    last: Cell<Option<usize>>,
    /// Where the headers were in the last frame that had some on screen.
    marks: RefCell<Option<Marks>>,
    /// How far the wheel moved the rows since (down positive).
    moved: Cell<Pixels>,
    /// The file a jump from code brought to the top.
    jump: Cell<Option<usize>>,
    /// How many files the diff shows.
    files: Cell<usize>,
    /// The files at the last render, for `begin`.
    fingerprint: Cell<u64>,
    /// The diff's bounds in the last frame.
    bounds: Cell<Bounds<Pixels>>,
    /// A press in the diff, until released: dragged past its edge, a
    /// selection scrolls it.
    pressed: Cell<bool>,
}

impl DiffPin {
    /// Before rendering the diff of `files`: the file pinned last, the one
    /// to draw a header for. Other files than last time: nothing known.
    pub fn begin(&self, files: &[DiffFile]) -> Option<usize> {
        let mut hasher = DefaultHasher::new();
        for file in files {
            file.path().hash(&mut hasher);
            file.additions().hash(&mut hasher);
            file.deletions().hash(&mut hasher);
        }
        let fingerprint = hasher.finish();
        if self.fingerprint.replace(fingerprint) != fingerprint {
            self.forget();
            self.last.set(None);
        }
        self.files.set(files.len());
        self.last.get().filter(|file| *file < files.len())
    }

    /// The diff may have moved anywhere: until a header shows, no file is
    /// known to be at the top.
    pub fn forget(&self) {
        self.marks.replace(None);
        self.jump.set(None);
    }

    /// Code scrolled a line of `file` to the top.
    pub fn jumped_to(&self, file: Option<usize>) {
        self.forget();
        self.jump.set(file);
    }

    /// Clears the headers seen; drawn before the diff, over all of it.
    /// Follows what moves the diff: the wheel; its scrollbar (pressed at
    /// its right edge) and a selection dragged past it, which forget.
    pub fn reset(pin: &Rc<Self>) -> impl IntoElement {
        let prepaint = pin.clone();
        let pin = pin.clone();
        canvas(
            move |bounds, window, _| {
                prepaint.bounds.set(bounds);
                prepaint.seen.borrow_mut().clear();
                window.insert_hitbox(bounds, HitboxBehavior::Normal)
            },
            move |bounds, hitbox, window, _| {
                let wheel = pin.clone();
                let scroll_hitbox = hitbox.clone();
                window.on_mouse_event(move |event: &ScrollEvent, phase, window, _| {
                    if phase == DispatchPhase::Capture && scroll_hitbox.should_handle_scroll(window)
                    {
                        // As the list applies it.
                        let delta = event.delta.pixel_delta(px(20.)).y;
                        wheel.moved.set(wheel.moved.get() + delta);
                    }
                });
                let press = pin.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, _| {
                    if phase == DispatchPhase::Capture && hitbox.is_hovered(window) {
                        if event.position.x > bounds.right() - px(16.) {
                            press.forget();
                        }
                        press.pressed.set(true);
                    }
                });
                let drag = pin.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, _| {
                    if phase == DispatchPhase::Capture
                        && drag.pressed.get()
                        && event.pressed_button == Some(MouseButton::Left)
                        && !bounds.contains(&event.position)
                    {
                        drag.forget();
                    }
                });
                let release = pin.clone();
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, _| {
                    if phase == DispatchPhase::Capture {
                        release.pressed.set(false);
                    }
                });
            },
        )
        .absolute()
        .size_full()
    }

    /// Goes in the prefix slot of file `file`'s header: records the
    /// vertical center of the header's content, which is the header's.
    pub fn probe(pin: &Rc<Self>, file: usize) -> AnyElement {
        let pin = pin.clone();
        canvas(
            move |bounds, _, _| pin.seen.borrow_mut().push((file, bounds.center().y)),
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .w_0()
        .into_any_element()
    }

    /// The file whose header is pinned under `edge` (the diff's first
    /// row's top) and how far up the next header pushes it. The pinned
    /// header is `height` tall with a line above and below; drawn one
    /// pixel above `edge` (its upper line on the diff's frame), its lower
    /// line lies on the next header's upper one.
    fn pin(&self, edge: Pixels, height: Pixels) -> Option<(usize, Pixels)> {
        let mut seen = self.seen.borrow().clone();
        seen.sort_by(|a, b| a.1.as_f32().total_cmp(&b.1.as_f32()));
        // Headers after the first have a line above: the first is a pixel
        // shorter there. Tops relative to the edge.
        let tops: Vec<(usize, Pixels)> = seen
            .iter()
            .map(|&(file, center)| {
                let line = if file == 0 { px(1.) } else { Pixels::ZERO };
                (file, center - height / 2. + line - edge)
            })
            .collect();
        let push = |next: Option<Pixels>| {
            next.map_or(Pixels::ZERO, |next| {
                (next - height + px(2.)).min(Pixels::ZERO)
            })
        };
        let header = height - px(1.);
        let view = self.bounds.get().bottom() - px(1.) - edge;
        let files = self.files.get();
        let jump = self.jump.take();
        let pinned = match tops.first() {
            Some(&(first, first_top)) => {
                self.marks.replace(Marks::seen(&tops, header, view, files));
                self.moved.set(Pixels::ZERO);
                if first_top < px(-0.5) {
                    Some((first, push(tops.get(1).map(|next| next.1))))
                } else if first_top > px(0.5) && first > 0 {
                    Some((first - 1, push(Some(first_top))))
                } else {
                    None
                }
            }
            None => {
                if let Some(file) = jump {
                    self.marks
                        .replace(Some(Marks::jump(file, header, view, files)));
                    self.moved.set(Pixels::ZERO);
                }
                self.marks
                    .borrow()
                    .as_ref()
                    .and_then(|marks| marks.file_at_top(self.moved.get(), files))
                    .map(|file| (file, Pixels::ZERO))
            }
        };
        self.last.set(pinned.map(|(file, _)| file));
        pinned.filter(|(_, shift)| *shift > -height)
    }

    /// The pinned header: `header` is file `file`'s (the file pinned
    /// last), shown where `pin` says once the diff has been laid out, or
    /// not at all when another file is pinned now: then the next frame
    /// draws that one. Put it after the diff, at its top-left corner,
    /// as wide as its rows.
    pub fn pinned(pin: &Rc<Self>, file: Option<usize>, header: Option<AnyElement>) -> Pinned {
        Pinned {
            pin: pin.clone(),
            file,
            header,
        }
    }
}

/// See [`DiffPin::pinned`].
pub struct Pinned {
    pin: Rc<DiffPin>,
    file: Option<usize>,
    header: Option<AnyElement>,
}

impl IntoElement for Pinned {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Pinned {
    type RequestLayoutState = Option<LayoutId>;
    type PrepaintState = bool;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let header = self
            .header
            .as_mut()
            .map(|header| header.request_layout(window, cx));
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let layout = window.request_layout(style, header, cx);
        (layout, header)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        header_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        // Without a header drawn, about a header's height: only the file
        // matters until the next frame draws its header.
        let height = header_layout.map_or(window.rem_size() * 2., |layout| {
            window.layout_bounds(layout).size.height
        });
        // The diff's rows start under its frame's upper line.
        let pinned = self.pin.pin(bounds.top() + px(1.), height);
        match (pinned, self.header.as_mut()) {
            (Some((file, shift)), Some(header)) if Some(file) == self.file => {
                window.with_element_offset(point(Pixels::ZERO, shift), |window| {
                    header.prepaint(window, cx)
                });
                true
            }
            (None, _) => false,
            _ => {
                window.request_animation_frame();
                false
            }
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        shown: &mut bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(header) = self.header.as_mut().filter(|_| *shown) {
            header.paint(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Mark, Marks};
    use gpui_kit::px;

    #[test]
    fn headers_seen_bound_their_unseen_neighbours() {
        let marks = Marks::seen(&[(1, px(-10.)), (2, px(200.))], px(30.), px(600.), 5);
        assert_eq!(
            marks,
            Some(Marks {
                first: 0,
                marks: vec![
                    Mark::AtMost(px(-40.)),
                    Mark::Exact(px(-10.)),
                    Mark::Exact(px(200.)),
                    Mark::AtLeast(px(600.)),
                ],
            })
        );
        // The first file has no header before it.
        let first = Marks::seen(&[(0, px(-5.))], px(30.), px(600.), 5);
        assert_eq!(first.map(|marks| marks.first), Some(0));
    }

    #[test]
    fn a_header_that_crossed_the_edge_unseen_still_counts() {
        let marks = Marks::seen(&[(1, px(-10.)), (2, px(200.))], px(30.), px(600.), 5)
            .expect("headers were seen");
        assert_eq!(marks.file_at_top(px(0.), 5), Some(1));
        // One wheel turn took file 2's header from below the edge to
        // above it without a frame in between.
        assert_eq!(marks.file_at_top(px(-250.), 5), Some(2));
        // File 3's header may have crossed too: nobody knows where it is.
        assert_eq!(marks.file_at_top(px(-700.), 5), None);
        // Back up past file 1's header, to a file of unknown length.
        assert_eq!(marks.file_at_top(px(60.), 5), None);
    }

    #[test]
    fn the_last_file_has_nothing_after_it() {
        let marks = Marks::seen(&[(4, px(-10.))], px(30.), px(600.), 5).expect("a header was seen");
        assert_eq!(marks.file_at_top(px(-5000.), 5), Some(4));
    }

    #[test]
    fn a_jump_to_a_line_knows_its_file_until_the_rows_move_far() {
        let marks = Marks::jump(3, px(30.), px(600.), 5);
        assert_eq!(marks.file_at_top(px(0.), 5), Some(3));
        assert_eq!(marks.file_at_top(px(-100.), 5), Some(3));
        assert_eq!(marks.file_at_top(px(-700.), 5), None);
        assert_eq!(marks.file_at_top(px(40.), 5), None);
    }
}
