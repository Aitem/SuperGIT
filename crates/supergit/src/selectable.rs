//! A selectable label with styled parts (drag, double click, `cmd-c`):
//! gpui-base's `SelectableText` lays out plain text only. And a "Copy"
//! button for text worth taking elsewhere (commands, paths).
//!
//! The text is laid out whole: an ellipsis would change what is laid out
//! and switch selection off, so a container clips it instead.

use std::ops::Range;

use gpui_kit::base::{
    TextSelection, TextSelectionHandle, TextSelectionRegistration, TextSelectionRun,
};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;

/// Reading order among the window's selectable text: apart from the
/// numbers other text gets, so a selection here takes in nothing else.
const ORDER: u64 = 1 << 50;

pub struct SelectableLabel {
    id: ElementId,
    handle: TextSelectionHandle,
    text: SharedString,
    styled: StyledText,
}

impl SelectableLabel {
    /// `highlights` style parts of `text` (ordered, not overlapping). The
    /// handle is the label's own: one handle, one label.
    pub fn new(
        id: impl Into<ElementId>,
        handle: TextSelectionHandle,
        text: impl Into<SharedString>,
        highlights: Vec<(Range<usize>, HighlightStyle)>,
    ) -> Self {
        let text = text.into();
        Self {
            id: id.into(),
            handle,
            styled: StyledText::new(text.clone()).with_highlights(highlights),
            text,
        }
    }
}

impl IntoElement for SelectableLabel {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for SelectableLabel {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        self.styled.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.styled
            .prepaint(id, inspector_id, bounds, &mut (), window, cx);
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let registration = TextSelectionRegistration::new(hitbox, bounds)
            .with_document_order(ORDER)
            .with_text_bounds(vec![bounds])
            .with_rendered_element(&self.handle, window, cx);
        self.handle.register(registration, window, cx);
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let layout = self.styled.layout().clone();
        let projection = self.handle.update_runs(
            &[
                TextSelectionRun::new(self.text.clone(), layout.clone(), bounds)
                    .with_document_order(ORDER),
            ],
            cx,
        );
        // A selection projected anew (a drag, a new layout) needs another
        // frame, as `SelectableText` does.
        let ranges: Painted = projection.ranges().to_vec();
        if let Some(id) = id {
            let changed = window.with_element_state(id, |painted: Option<Painted>, _| {
                (painted.as_ref() != Some(&ranges), ranges.clone())
            });
            if changed {
                window.refresh();
            }
        }
        let color = cx.theme().selection;
        for range in ranges.into_iter().flatten() {
            paint_selection(&layout, range, color, window);
        }
        self.styled
            .paint(id, inspector_id, bounds, &mut (), &mut (), window, cx);
    }
}

/// The projection painted last frame.
type Painted = Vec<Option<Range<usize>>>;

/// Ends the window's text-selection drag once the left button is up: one
/// in every window's root view.
///
/// Every press that nothing holds off starts a drag, and gpui-base ends it
/// when the release bubbles up to the window's root. A control that stops
/// the release on its way (gpui-component's Combobox and Select open on
/// release and swallow it, as the issue pickers do) or a release the
/// window never gets (a window move from a header row: AppKit keeps it)
/// leaves the drag going, and the pointer goes on selecting text with no
/// button held. Every release passes the capture phase first; a move
/// without the button catches a release that never came.
pub fn release_ends_selection() -> impl IntoElement {
    canvas(
        |_, _, _| {},
        |_, _, window, _| {
            window.on_mouse_event(|event: &MouseUpEvent, phase, window, cx| {
                if phase.capture() && event.button == MouseButton::Left {
                    TextSelection::end(window, cx);
                }
            });
            window.on_mouse_event(|event: &MouseMoveEvent, phase, window, cx| {
                if phase.capture() && event.pressed_button != Some(MouseButton::Left) {
                    TextSelection::end(window, cx);
                }
            });
        },
    )
    .absolute()
}

fn paint_selection(layout: &TextLayout, range: Range<usize>, color: Hsla, window: &mut Window) {
    let (Some(start), Some(end)) = (
        layout.position_for_index(range.start),
        layout.position_for_index(range.end),
    ) else {
        return;
    };
    // One line: the label never wraps.
    let quad = Bounds::from_corners(start, point(end.x, end.y + layout.line_height()));
    window.paint_quad(fill(quad, color));
}

/// A "Copy" button beside text the user takes elsewhere (a command to run,
/// a path): it puts `value` on the clipboard and says "Copied" for two
/// seconds. The text itself stays selectable too.
#[derive(IntoElement)]
pub struct CopyButton {
    id: ElementId,
    value: SharedString,
    tooltip: SharedString,
}

impl CopyButton {
    /// `tooltip` says what is copied ("Copy the install command").
    pub fn new(
        id: impl Into<ElementId>,
        value: impl Into<SharedString>,
        tooltip: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            value: value.into(),
            tooltip: tooltip.into(),
        }
    }
}

impl RenderOnce for CopyButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        use gpui_kit::assets::IconName;
        use gpui_kit::component::Sizable as _;
        use gpui_kit::component::button::Button;
        let copied = window.use_keyed_state(self.id.clone(), cx, |_, _| false);
        let done = *copied.read(cx);
        let value = self.value;
        Button::new(self.id)
            .small()
            .outline()
            .icon(if done {
                IconName::Check
            } else {
                IconName::Copy
            })
            .label(if done { "Copied" } else { "Copy" })
            .tooltip(self.tooltip)
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                cx.write_to_clipboard(ClipboardItem::new_string(value.to_string()));
                copied.update(cx, |copied, cx| {
                    *copied = true;
                    cx.notify();
                });
                let copied = copied.clone();
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(2))
                        .await;
                    copied.update(cx, |copied, cx| {
                        *copied = false;
                        cx.notify();
                    });
                })
                .detach();
            })
    }
}
