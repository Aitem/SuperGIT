//! The whole app's zoom: View ▸ Zoom In / Zoom Out / Actual Size
//! (`MOD-+`, `MOD--`, `MOD-0`), saved as `settings.json` `zoom`.
//!
//! GPUI draws a window at its display's scale and has no zoom of its own,
//! so the app scales what it sizes. gpui-kit's components and text measure
//! in rems, and its `Root` makes the theme's `font_size` the window's rem
//! size every frame: [`apply`] scales that. The app's own lengths are
//! layout units, turned into the window's points by [`px`] (imported over
//! `gpui_kit::px` in `app.rs` and `chat.rs`; their submodules inherit it).
//! What the window measures (its viewport, a split panel's size) comes back
//! through [`units`]. Window geometry (bounds, mouse positions) and the
//! native window buttons stay in points: `gpui_kit::px`.

use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use gpui_kit::component::{ActiveTheme as _, Theme};
use gpui_kit::*;

actions!(supergit, [ZoomIn, ZoomOut, ActualSize]);

/// The zooms `cmd-+` / `cmd--` step through, as a browser's.
const STEPS: [f32; 10] = [0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0];

/// A saved zoom outside this is ignored.
const SANE: RangeInclusive<f32> = 0.5..=3.0;

/// The zoom in effect as `f32` bits (1.0 at start): read by [`px`], which
/// has no `App` at hand.
static FACTOR: AtomicU32 = AtomicU32::new(0x3f80_0000);

/// The zoom's state: the theme's own rem size, and the pending save. Set
/// again on every change, so views observe it.
pub struct Zoom {
    rem: Pixels,
    /// Saves the latest zoom once the keys settle; held only to be dropped
    /// (cancelled) by every newer one.
    _save: Option<Task<()>>,
}

impl Global for Zoom {}

/// The zoom in effect: 1 is actual size.
pub fn factor() -> f32 {
    f32::from_bits(FACTOR.load(Ordering::Relaxed))
}

/// The zoom in percent, for messages.
pub fn percent() -> u32 {
    (factor() * 100.).round() as u32
}

/// A length of the app's layout, in the window's points at this zoom.
pub fn px(units: f32) -> Pixels {
    gpui_kit::px(units * factor())
}

/// A length the window measured, in layout units: [`px`] gives it back.
pub fn units(length: Pixels) -> f32 {
    length.as_f32() / factor()
}

/// Load the saved zoom and register its actions; call once at startup,
/// after the theme is set and before any window opens.
pub fn init(cx: &mut App) {
    let zoom = crate::settings::load()
        .zoom
        .filter(|zoom| SANE.contains(zoom))
        .unwrap_or(1.);
    FACTOR.store(zoom.to_bits(), Ordering::Relaxed);
    cx.set_global(Zoom {
        rem: cx.theme().font_size,
        _save: None,
    });
    apply(cx);
    cx.on_action(|_: &ZoomIn, cx| set(next(factor(), true), cx));
    cx.on_action(|_: &ZoomOut, cx| set(next(factor(), false), cx));
    cx.on_action(|_: &ActualSize, cx| set(1., cx));
    #[cfg(feature = "screenshot")]
    debug_zoom(cx);
}

/// Screenshot builds: `SUPERGIT_DEBUG_ZOOM=in,in` (or `out`, `reset`) zooms
/// that way three seconds after startup, a step a second, as the keys do.
#[cfg(feature = "screenshot")]
fn debug_zoom(cx: &mut App) {
    let Ok(steps) = std::env::var("SUPERGIT_DEBUG_ZOOM") else {
        return;
    };
    let steps: Vec<String> = steps.split(',').map(|step| step.trim().into()).collect();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_secs(2)).await;
        for step in steps {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            cx.update(|cx| match step.as_str() {
                "in" => cx.dispatch_action(&ZoomIn),
                "out" => cx.dispatch_action(&ZoomOut),
                _ => cx.dispatch_action(&ActualSize),
            });
        }
    })
    .detach();
}

/// Scale the theme's rem size to the zoom; again after anything that
/// reloads the theme (an appearance change).
pub fn apply(cx: &mut App) {
    let Some(rem) = cx.try_global::<Zoom>().map(|zoom| zoom.rem) else {
        return;
    };
    let size = rem * factor();
    if cx.theme().font_size != size {
        Theme::update(cx, |theme| theme.font_size = size);
    }
    zoom_code_blocks(cx);
}

/// Markdown's code blocks (the chat's answers, PR and issue bodies, the
/// Files plugin's Markdown) take their text size in points, not rems, from
/// gpui-base's theme (`mono_md`), which every theme change rebuilds from
/// gpui-kit's unzoomed `mono_font_size`: scale it after each.
fn zoom_code_blocks(cx: &mut App) {
    let size = cx.theme().mono_font_size * factor();
    let now = cx
        .try_global::<base::Theme>()
        .map(|theme| theme.tokens.typography.mono_md.size);
    if now != Some(size) {
        base::Theme::global_mut(cx).tokens.typography.mono_md.size = size;
    }
}

/// Zoom to `zoom`, redraw every window and save it.
fn set(zoom: f32, cx: &mut App) {
    if zoom == factor() {
        return;
    }
    FACTOR.store(zoom.to_bits(), Ordering::Relaxed);
    let save = cx.spawn(async move |cx| {
        let executor = cx.background_executor().clone();
        executor.timer(Duration::from_millis(400)).await;
        executor
            .spawn(async move {
                let mut settings = crate::settings::load();
                settings.zoom = (zoom != 1.).then_some(zoom);
                crate::settings::save(&settings);
            })
            .await;
    });
    let rem = cx.global::<Zoom>().rem;
    cx.set_global(Zoom {
        rem,
        _save: Some(save),
    });
    apply(cx);
}

/// The step after `now`, up or down; `now` at either end stays.
fn next(now: f32, up: bool) -> f32 {
    const NEAR: f32 = 0.001;
    let found = if up {
        STEPS.iter().find(|&&step| step > now + NEAR)
    } else {
        STEPS.iter().rev().find(|&&step| step < now - NEAR)
    };
    found.copied().unwrap_or(now)
}

#[cfg(test)]
mod tests {
    use super::next;

    #[test]
    fn steps_go_through_the_list_and_stop_at_its_ends() {
        assert_eq!(next(1., true), 1.1);
        assert_eq!(next(1., false), 0.9);
        assert_eq!(next(2., true), 2.);
        assert_eq!(next(0.67, false), 0.67);
    }

    #[test]
    fn a_zoom_between_steps_goes_to_the_nearest_one_that_way() {
        assert_eq!(next(1.2, true), 1.25);
        assert_eq!(next(1.2, false), 1.1);
        assert_eq!(next(2.5, false), 2.);
        assert_eq!(next(0.6, true), 0.67);
    }
}
