//! The usage limits at the sidebar's foot (`crate::limits` reads them):
//! the agent of the conversation on screen (else the one shown last), its
//! account's email, then each window of its plan: what it is, the share
//! used, a bar, when it starts over. The collapsed sidebar's rail keeps the
//! fullest window's share at its foot.

use std::cell::Cell;
use std::time::SystemTime;

use gpui_kit::component::spinner::Spinner;
use sg_agents::limits::{Limit, Severity};

use super::*;
use crate::limits::AgentLimits;

/// The limits' part of the window.
pub(super) struct LimitsView {
    pub(super) limits: Entity<AgentLimits>,
    /// The agent shown last: kept while no conversation is on screen.
    provider: Cell<Provider>,
    /// The email's and the error's selections (`cmd-c` copies them).
    email_selection: gpui_kit::base::TextSelectionHandle,
    error_selection: gpui_kit::base::TextSelectionHandle,
}

impl LimitsView {
    /// `focus`: the window's, which a selection takes so `cmd-c` reaches
    /// the window's copy (as the header's title does).
    pub(super) fn new(
        provider: Provider,
        focus: &FocusHandle,
        cx: &mut Context<SuperGitApp>,
    ) -> (Self, Subscription) {
        let selection = |cx: &mut Context<SuperGitApp>| {
            let handle = gpui_kit::base::TextSelectionHandle::new("", cx);
            let focus = focus.clone();
            handle.focus_with(move |window, cx| window.focus(&focus, cx), cx);
            handle
        };
        let email_selection = selection(cx);
        let error_selection = selection(cx);
        let limits = cx.new(AgentLimits::new);
        let subscription = cx.observe(&limits, |_, _, cx| cx.notify());
        let view = Self {
            limits,
            provider: Cell::new(provider),
            email_selection,
            error_selection,
        };
        (view, subscription)
    }
}

impl SuperGitApp {
    /// The agent whose limits show: the conversation's on screen, else
    /// the one shown last.
    fn limits_provider(&self, cx: &App) -> Provider {
        if let Some((provider, _)) = self
            .selected
            .as_deref()
            .and_then(|path| self.header_conversation(path, cx))
        {
            self.limits.provider.set(provider);
        }
        self.limits.provider.get()
    }

    /// A turn of `provider` ended: its windows moved.
    pub(super) fn limits_turn_ended(&self, provider: Provider, cx: &mut Context<Self>) {
        self.limits
            .limits
            .update(cx, |limits, cx| limits.turn_ended(provider, cx));
    }

    /// Screenshot builds: `SUPERGIT_DEBUG_LIMITS=normal|warning|reading|
    /// failed|none` shows made-up limits in that state.
    #[cfg(feature = "screenshot")]
    pub(super) fn debug_limits(&mut self, cx: &mut Context<Self>) {
        if let Ok(state) = std::env::var("SUPERGIT_DEBUG_LIMITS") {
            self.limits
                .limits
                .update(cx, |limits, _| limits.debug(&state));
        }
    }

    /// The sidebar's foot: the agent and its account, then its windows.
    pub(super) fn render_limits(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let provider = self.limits_provider(cx);
        self.limits
            .limits
            .update(cx, |limits, cx| limits.want(provider, cx));
        let (limits, error, reading) = {
            let reading = self.limits.limits.read(cx).reading(provider);
            (
                reading.limits.clone(),
                reading.error.clone(),
                reading.reading,
            )
        };
        let email = limits.as_ref().and_then(|l| l.email.clone());
        let header = h_flex()
            .h(px(20.))
            .gap_1p5()
            .items_center()
            .text_xs()
            .child(
                crate::icons::agent_icon(provider)
                    .with_size(px(14.))
                    .flex_none(),
            )
            .child(
                div()
                    .flex_none()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(provider.label()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_color(theme.muted_foreground)
                    .when_some(email, |el, email| {
                        el.child(crate::selectable::SelectableLabel::new(
                            "limits-email",
                            self.limits.email_selection.clone(),
                            email,
                            Vec::new(),
                        ))
                    }),
            )
            .child(
                Button::new("limits-reload")
                    .icon(IconName::RefreshCw)
                    .xsmall()
                    .ghost()
                    .flex_none()
                    .loading(reading)
                    .disabled(reading)
                    .tooltip(if reading {
                        format!("Reading {}'s limits…", provider.label())
                    } else {
                        format!("Read {}'s limits again", provider.label())
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.limits
                            .limits
                            .update(cx, |limits, cx| limits.reload(provider, cx));
                    })),
            );
        let body: AnyElement = match &limits {
            Some(limits) if limits.windows.is_empty() => div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("No plan limits: this account pays per use")
                .into_any_element(),
            Some(limits) => v_flex()
                .gap_2()
                .children(
                    limits
                        .windows
                        .iter()
                        .enumerate()
                        .map(|(ix, limit)| limit_row(ix, limit, &theme)),
                )
                .into_any_element(),
            None if error.is_some() => div().into_any_element(),
            None => h_flex()
                .h(px(16.))
                .gap_1p5()
                .items_center()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(Spinner::new().xsmall().color(theme.muted_foreground))
                .child("Reading the limits…")
                .into_any_element(),
        };
        // Selectable: an error message is worth taking elsewhere.
        let error = error.map(|error| {
            h_flex()
                .gap_1p5()
                .items_start()
                .text_xs()
                .text_color(theme.danger)
                .child(Icon::new(IconName::TriangleAlert).xsmall().mt(px(2.)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(crate::selectable::SelectableLabel::new(
                            "limits-error",
                            self.limits.error_selection.clone(),
                            if limits.is_some() {
                                format!("Could not read them again: {error}")
                            } else {
                                format!("Could not read the limits: {error}")
                            },
                            Vec::new(),
                        )),
                )
        });
        v_flex()
            .id("sidebar-limits")
            .flex_none()
            .w_full()
            .min_w_0()
            .px_3()
            .pt_2()
            .pb_2p5()
            .gap_2()
            .border_t_1()
            .border_color(theme.sidebar_border)
            .child(header)
            .child(body)
            .children(error)
            .into_any_element()
    }

    /// The collapsed sidebar's limits square: the fullest window's share
    /// (the agent's mark until there is one), the windows beside it on
    /// hover. A click expands the sidebar.
    pub(super) fn render_limits_rail_square(
        &self,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let provider = self.limits_provider(cx);
        self.limits
            .limits
            .update(cx, |limits, cx| limits.want(provider, cx));
        let reading = self.limits.limits.read(cx).reading(provider);
        let name = provider.label();
        let headline = reading.limits.as_ref().and_then(|l| l.headline()).cloned();
        let label = match (&reading.limits, &reading.error) {
            (Some(limits), _) if !limits.windows.is_empty() => {
                let windows: Vec<String> = limits
                    .windows
                    .iter()
                    .map(|w| {
                        let mut text = format!("{} {}", w.label, used(w.percent));
                        if let Some(at) = w.resets_at {
                            text.push_str(&format!(" ({})", reset_text(at, SystemTime::now())));
                        }
                        text
                    })
                    .collect();
                format!("{name} · {}", windows.join(" · "))
            }
            (Some(_), _) => format!("{name}: no plan limits"),
            (None, Some(error)) => format!("{name}'s limits: {error}"),
            (None, None) => format!("{name}'s limits: reading…"),
        };
        let mark: AnyElement = match &headline {
            Some(limit) => div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(match limit.severity {
                    Severity::Normal => theme.muted_foreground,
                    Severity::Warning => theme.warning,
                    Severity::Critical => theme.danger,
                })
                .child(format!("{:.0}%", limit.percent))
                .into_any_element(),
            None => crate::icons::agent_icon(provider)
                .with_size(gpui_kit::component::Size::Medium)
                .into_any_element(),
        };
        let square = rail_square("rail-limits", theme.sidebar_border)
            .border_b_0()
            .border_t_1()
            .hover(|el| el.bg(theme.list_hover))
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_sidebar(&ToggleSidebar, window, cx);
            }))
            .child(mark);
        rail_label(
            "rail-limits-label",
            label.into(),
            square,
            LabelSide::Right,
            theme,
        )
        .into_any_element()
    }
}

/// A window: its name and share used, a bar, when it starts over.
fn limit_row(ix: usize, limit: &Limit, theme: &gpui_kit::component::Theme) -> AnyElement {
    let color = match limit.severity {
        Severity::Normal => theme.blue,
        Severity::Warning => theme.warning,
        Severity::Critical => theme.danger,
    };
    let fraction = (limit.percent / 100.).clamp(0., 1.) as f32;
    v_flex()
        .id(("limit", ix))
        .gap_1()
        .text_xs()
        .child(
            h_flex()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(limit.label.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_color(match limit.severity {
                            Severity::Normal => theme.muted_foreground,
                            Severity::Warning | Severity::Critical => color,
                        })
                        .child(used(limit.percent)),
                ),
        )
        .child(
            div()
                .w_full()
                .h(px(4.))
                .rounded_full()
                .bg(theme.border)
                .child(
                    div()
                        .h_full()
                        .w(relative(fraction))
                        .rounded_full()
                        .bg(color),
                ),
        )
        .when_some(limit.resets_at, |el, at| {
            el.child(
                div()
                    .truncate()
                    .text_color(theme.muted_foreground)
                    .child(reset_text(at, SystemTime::now())),
            )
        })
        .into_any_element()
}

fn used(percent: f64) -> String {
    format!("{percent:.0}% used")
}

/// When a window starts over: "Resets in 42 min" / "in 3 h 12 min" within
/// a day, else the local day and time ("Resets Fri, 19 Dec at 01:00").
fn reset_text(at: SystemTime, now: SystemTime) -> String {
    let minutes = at
        .duration_since(now)
        .unwrap_or_default()
        .as_secs()
        .div_ceil(60);
    match minutes {
        0 => "Resets in a moment".to_string(),
        1..60 => format!("Resets in {minutes} min"),
        60..1440 => match minutes % 60 {
            0 => format!("Resets in {} h", minutes / 60),
            rest => format!("Resets in {} h {rest} min", minutes / 60),
        },
        _ => chrono::DateTime::<chrono::Local>::from(at)
            .format("Resets %a, %-d %b at %H:%M")
            .to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::{reset_text, used};

    #[test]
    fn reset_times_read_as_minutes_hours_or_a_day() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let after = |secs: u64| reset_text(now + Duration::from_secs(secs), now);
        assert_eq!(
            reset_text(now - Duration::from_secs(5), now),
            "Resets in a moment"
        );
        assert_eq!(after(30), "Resets in 1 min");
        assert_eq!(after(42 * 60), "Resets in 42 min");
        assert_eq!(after(3 * 3600), "Resets in 3 h");
        assert_eq!(after(3 * 3600 + 12 * 60), "Resets in 3 h 12 min");
        assert!(after(40 * 3600).starts_with("Resets "));
        assert!(after(40 * 3600).contains(" at "));
        assert_eq!(used(36.7), "37% used");
    }
}
