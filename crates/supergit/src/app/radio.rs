//! The radio in the window (`crate::radio` plays it). Its square sits under
//! the right rail's review squares and says what the radio does while its
//! panel is hidden: a note when it is off, sound bars while it plays, a
//! pause mark, a spinner while a track opens, a warning when it stopped on
//! an error; hovered, the track's name. Its panel (`ReviewTab::Radio`): the
//! track on, its progress (click to seek), Previous / Play-Pause / Next,
//! the volume, and the playlist link by link (click a track to play it).

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::spinner::Spinner;
use sg_radio::{Track, clock};

use super::*;
use crate::radio::{Radio, Status};

actions!(
    supergit,
    [
        ToggleRadio,
        RadioPlayPause,
        RadioNextTrack,
        RadioPreviousTrack
    ]
);

/// The radio's part of the window.
pub(super) struct RadioView {
    pub(super) radio: Entity<Radio>,
    volume: Entity<SliderState>,
    /// The progress bar, for seeking with a click.
    bar: Rc<Cell<Bounds<Pixels>>>,
    scroll: ScrollHandle,
    /// The install command's selection (`cmd-c` copies it).
    hint_selection: gpui_kit::base::TextSelectionHandle,
    /// The radio's revision drawn last: the clock alone redraws only the
    /// panel.
    revision: u64,
}

impl RadioView {
    /// `focus`: the window's, which a selection takes so `cmd-c` reaches
    /// the window's copy (as the header's title does).
    pub(super) fn new(
        settings: &crate::settings::Settings,
        focus: &FocusHandle,
        cx: &mut Context<SuperGitApp>,
    ) -> (Self, Vec<Subscription>) {
        let hint_selection = gpui_kit::base::TextSelectionHandle::new("", cx);
        hint_selection.focus_with(
            {
                let focus = focus.clone();
                move |window, cx| window.focus(&focus, cx)
            },
            cx,
        );
        let volume_now = settings.radio_volume();
        let radio = cx.new(|_| Radio::new(settings.radio_links.clone(), volume_now));
        let volume = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(100.)
                .step(1.)
                .default_value(volume_now as f32)
        });
        let subscriptions = vec![
            cx.observe(&radio, |this, radio, cx| {
                let revision = radio.read(cx).revision();
                if revision != this.radio.revision || this.radio_shown() {
                    this.radio.revision = revision;
                    cx.notify();
                }
            }),
            cx.subscribe(&volume, |this, _, event: &SliderEvent, cx| match event {
                SliderEvent::Change(value) => {
                    let volume = f64::from(value.start());
                    this.radio
                        .radio
                        .update(cx, |radio, cx| radio.set_volume(volume, cx));
                }
                // Saved once the hand lets go, not on every step; on this
                // thread, as every settings change (one file).
                SliderEvent::Release(value) => {
                    let mut settings = crate::settings::load();
                    settings.radio_volume = Some(f64::from(value.start()));
                    crate::settings::save(&settings);
                }
            }),
        ];
        let view = Self {
            radio,
            volume,
            bar: Rc::new(Cell::new(Bounds::default())),
            scroll: ScrollHandle::new(),
            hint_selection,
            revision: 0,
        };
        (view, subscriptions)
    }
}

impl SuperGitApp {
    /// The radio's panel is on screen.
    pub(super) fn radio_shown(&self) -> bool {
        self.review_shown() && self.tab == ReviewTab::Radio
    }

    /// View ▸ Radio: shows or hides the radio's panel.
    pub(super) fn toggle_radio(
        &mut self,
        _: &ToggleRadio,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected.is_none() {
            return;
        }
        self.toggle_review(ReviewTab::Radio, window, cx);
    }

    pub(super) fn radio_play_pause(
        &mut self,
        _: &RadioPlayPause,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.radio.radio.update(cx, |radio, cx| radio.toggle(cx));
    }

    pub(super) fn radio_next(
        &mut self,
        _: &RadioNextTrack,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.radio.radio.update(cx, |radio, cx| radio.next(cx));
    }

    pub(super) fn radio_previous(
        &mut self,
        _: &RadioPreviousTrack,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.radio.radio.update(cx, |radio, cx| radio.previous(cx));
    }

    /// Screenshot builds: `SUPERGIT_DEBUG_RADIO=playing|paused|loading|
    /// failed|missing` shows the radio in that state, without mpv or yt-dlp.
    #[cfg(feature = "screenshot")]
    pub(super) fn debug_radio(&mut self, cx: &mut Context<Self>) {
        if let Ok(state) = std::env::var("SUPERGIT_DEBUG_RADIO") {
            self.radio
                .radio
                .update(cx, |radio, cx| radio.debug(&state, cx));
        }
    }

    /// The rail's radio square: what the radio does, in its icon.
    pub(super) fn render_radio_square(
        &self,
        open: bool,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use gpui_kit::component::Size;
        let radio = self.radio.radio.read(cx);
        let status = radio.status();
        let title = radio.now().map(|now| now.track.title.clone());
        let shown = open && self.tab == ReviewTab::Radio;
        let label = match (status, &title) {
            (Status::Playing, Some(title)) => format!("Radio · Playing: {title}"),
            (Status::Paused, Some(title)) => format!("Radio · Paused: {title}"),
            (Status::Loading, Some(title)) => format!("Radio · Opening: {title}"),
            (Status::Buffering, Some(title)) => format!("Radio · Buffering: {title}"),
            (Status::Failed, _) => {
                format!("Radio · Stopped: {}", radio.error().unwrap_or("an error"))
            }
            _ => "Radio".to_string(),
        };
        // Shapes, not only colors: bars while it plays, a pause mark, a
        // spinner, a warning.
        let color = if shown || status != Status::Off {
            theme.foreground
        } else {
            theme.muted_foreground
        };
        let icon = match status {
            Status::Loading | Status::Buffering => Spinner::new()
                .with_size(Size::Medium)
                .color(theme.muted_foreground)
                .into_any_element(),
            Status::Playing => Icon::new(IconName::AudioLines)
                .with_size(Size::Medium)
                .text_color(theme.blue)
                .into_any_element(),
            Status::Off | Status::Paused | Status::Failed => Icon::new(IconName::Music)
                .with_size(Size::Medium)
                .text_color(color)
                .into_any_element(),
        };
        let badge = match status {
            Status::Paused => Some((IconName::Pause, theme.foreground)),
            Status::Failed => Some((IconName::TriangleAlert, theme.danger)),
            _ => None,
        };
        let square = rail_square("rail-radio", theme.border)
            .border_b_0()
            .relative()
            .when(shown, |el| el.bg(theme.sidebar_accent))
            .hover(|el| {
                el.bg(if shown {
                    theme.sidebar_accent
                } else {
                    theme.list_hover
                })
            })
            .on_click(
                cx.listener(|this, _, window, cx| this.toggle_review(ReviewTab::Radio, window, cx)),
            )
            .child(icon)
            .when_some(badge, |el, (badge, badge_color)| {
                el.child(
                    div()
                        .absolute()
                        .right(px(10.))
                        .bottom(px(10.))
                        .size(px(14.))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(if shown {
                            theme.sidebar_accent
                        } else {
                            theme.background
                        })
                        .child(Icon::new(badge).with_size(px(10.)).text_color(badge_color)),
                )
            });
        rail_label(
            "rail-radio-label",
            label.into(),
            square,
            LabelSide::Left,
            theme,
        )
        .into_any_element()
    }

    /// The radio's panel.
    pub(super) fn render_radio(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        self.radio.radio.update(cx, |radio, cx| radio.activate(cx));
        let radio = self.radio.radio.read(cx);
        let links = !radio.links().is_empty();
        let tools_ready = radio.tools().is_some_and(sg_radio::Tools::ready);
        let listing = radio.listing();
        let bar = toolbar(&theme)
            .gap_2()
            .child(
                Icon::new(IconName::Music)
                    .small()
                    .text_color(theme.muted_foreground),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Radio"),
            )
            .child(div().flex_1())
            .child(
                Button::new("radio-reload")
                    .icon(IconName::RefreshCw)
                    .small()
                    .ghost()
                    .loading(listing)
                    .disabled(!links || !tools_ready || listing)
                    .tooltip(if !links {
                        "No links to list: add them in Settings ▸ Radio"
                    } else if !tools_ready {
                        "yt-dlp lists the links: install it first"
                    } else if listing {
                        "Listing the links' tracks…"
                    } else {
                        "List the links' tracks again from YouTube"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.radio.radio.update(cx, |radio, cx| radio.reload(cx));
                    })),
            )
            .child(
                Button::new("radio-edit")
                    .icon(IconName::Settings)
                    .small()
                    .ghost()
                    .tooltip("Edit the playlist in Settings")
                    .on_click(cx.listener(|_, _, _, cx| open_radio_settings(cx))),
            );
        let body = if let Some(notice) = self.radio_notice(&theme, cx) {
            notice
        } else {
            v_flex()
                .size_full()
                .child(self.render_radio_player(&theme, cx))
                .child(self.render_radio_playlist(&theme, cx))
                .into_any_element()
        };
        v_flex()
            .size_full()
            .child(bar)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    /// What keeps the radio from playing at all: no links, no tools.
    fn radio_notice(
        &self,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let radio = self.radio.radio.read(cx);
        let notice = |title: &str, detail: String| {
            v_flex()
                .p_4()
                .gap_2()
                .text_sm()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title.to_string()),
                )
                .child(div().text_color(theme.muted_foreground).child(detail))
        };
        if radio.links().is_empty() {
            return Some(
                notice(
                    "No playlist yet",
                    "Add YouTube links in Settings ▸ Radio, one per line: videos, playlists \
                     or mixes. They play in that order, the last back to the first."
                        .to_string(),
                )
                .child(
                    h_flex().child(
                        Button::new("radio-open-settings")
                            .label("Open Settings")
                            .small()
                            .outline()
                            .tooltip(format!("Edit the radio's playlist ({MOD}-,)"))
                            .on_click(cx.listener(|_, _, _, cx| open_radio_settings(cx))),
                    ),
                )
                .into_any_element(),
            );
        }
        let Some(tools) = radio.tools() else {
            return Some(
                notice("Looking for mpv and yt-dlp…", String::new())
                    .child(Spinner::new().small().color(theme.muted_foreground))
                    .into_any_element(),
            );
        };
        if tools.ready() {
            return None;
        }
        let looking = radio.looking_for_tools();
        let missing = tools.missing().join(" and ");
        let mut detail = format!(
            "The radio needs {missing}: mpv plays the sound, yt-dlp reads the YouTube links."
        );
        for problem in [&tools.mpv, &tools.ytdlp]
            .into_iter()
            .filter_map(|tool| tool.as_ref().err())
            .filter(|problem| !problem.ends_with("was not found"))
        {
            detail.push(' ');
            detail.push_str(problem);
            detail.push('.');
        }
        let hint = tools.install_hint().unwrap_or_default();
        Some(
            notice(&format!("Install {missing}"), detail)
                // Selectable and copyable: a command to run elsewhere.
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(theme.muted)
                                .min_w_0()
                                .overflow_hidden()
                                .font_family(theme.mono_font_family.clone())
                                .text_xs()
                                .child(crate::selectable::SelectableLabel::new(
                                    "radio-install-hint",
                                    self.radio.hint_selection.clone(),
                                    hint.clone(),
                                    Vec::new(),
                                )),
                        )
                        .child(crate::selectable::CopyButton::new(
                            "radio-copy-install",
                            hint,
                            "Copy the install command",
                        )),
                )
                .child(
                    h_flex().child(
                        Button::new("radio-look-again")
                            .label("Check Again")
                            .small()
                            .outline()
                            .loading(looking)
                            .disabled(looking)
                            .tooltip("Look for mpv and yt-dlp again, once installed")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.radio
                                    .radio
                                    .update(cx, |radio, cx| radio.look_for_tools(cx));
                            })),
                    ),
                )
                .into_any_element(),
        )
    }

    /// The track on, its progress, the controls and the volume.
    fn render_radio_player(
        &self,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let radio = self.radio.radio.read(cx);
        let status = radio.status();
        let now = radio.now().cloned();
        let position = radio.position();
        let duration = radio.duration();
        let has_tracks = radio.sources().iter().any(|source| {
            source
                .listing
                .as_ref()
                .is_some_and(|l| !l.tracks.is_empty())
        });
        let (title, subtitle) = match &now {
            Some(now) => (
                now.track.title.clone(),
                [
                    now.track.channel.clone(),
                    radio.source_title(&now.link).map(str::to_string),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · "),
            ),
            None => (
                "Nothing on yet".to_string(),
                if has_tracks {
                    "Play starts the playlist's first track".to_string()
                } else {
                    "Listing the playlist's tracks…".to_string()
                },
            ),
        };
        let count = radio
            .sources()
            .iter()
            .filter_map(|source| source.listing.as_ref())
            .map(|listing| listing.tracks.len())
            .sum::<usize>();
        let place = now.as_ref().and_then(|now| {
            radio
                .sources()
                .iter()
                .filter_map(|source| {
                    source
                        .listing
                        .as_ref()
                        .map(|listing| (source.link.as_str(), listing))
                })
                .flat_map(|(link, listing)| listing.tracks.iter().map(move |t| (link, t)))
                .position(|(link, track)| link == now.link && track.id == now.track.id)
                .map(|ix| format!("Track {} of {count}", ix + 1))
        });
        let volume = radio.volume();
        let error = radio.error().map(str::to_string);
        let fraction = match (duration, &now) {
            (Some(duration), Some(_)) if duration > 0. => (position / duration).clamp(0., 1.),
            _ => 0.,
        };
        let seekable = duration.is_some() && matches!(status, Status::Playing | Status::Paused);
        let bounds = self.radio.bar.clone();
        let progress = div()
            .id("radio-progress")
            .relative()
            .w_full()
            .h(px(14.))
            .flex()
            .items_center()
            .when(seekable, |el| el.cursor_pointer())
            .child(
                div()
                    .w_full()
                    .h(px(4.))
                    .rounded_full()
                    .bg(theme.border)
                    .child(
                        div()
                            .h_full()
                            .w(relative(fraction as f32))
                            .rounded_full()
                            .bg(theme.blue),
                    ),
            )
            .child({
                let bounds = bounds.clone();
                canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
            })
            .when(seekable, |el| {
                el.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        let b = bounds.get();
                        let width = b.size.width.as_f32();
                        if width > 0. {
                            let fraction =
                                f64::from((event.position.x - b.origin.x).as_f32() / width);
                            this.radio
                                .radio
                                .update(cx, |radio, cx| radio.seek_to(fraction, cx));
                        }
                    }),
                )
            });
        let times = h_flex()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(div().child(if now.is_some() {
                clock(position)
            } else {
                String::new()
            }))
            .child(div().flex_1())
            .child(div().child(match (duration, &now) {
                (Some(duration), Some(_)) => clock(duration),
                (None, Some(_)) => "Live".to_string(),
                _ => String::new(),
            }));
        let playing = matches!(status, Status::Playing | Status::Buffering);
        let can_play = now.is_some() || has_tracks;
        let can_step = has_tracks;
        let controls = h_flex()
            .gap_2()
            .items_center()
            .child(
                Button::new("radio-previous")
                    .icon(IconName::SkipBack)
                    .ghost()
                    .disabled(!can_step)
                    .tooltip("Previous track, or this one from its start")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.radio.radio.update(cx, |radio, cx| radio.previous(cx));
                    })),
            )
            .child(
                Button::new("radio-play")
                    .icon(if playing || status == Status::Loading {
                        IconName::Pause
                    } else {
                        IconName::Play
                    })
                    .primary()
                    .large()
                    .rounded_full()
                    .disabled(!can_play)
                    .tooltip(match status {
                        Status::Playing | Status::Buffering | Status::Loading => "Pause",
                        Status::Paused => "Go on playing",
                        Status::Off | Status::Failed if can_play => "Play the radio",
                        _ => "No track listed yet",
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.radio.radio.update(cx, |radio, cx| radio.toggle(cx));
                    })),
            )
            .child(
                Button::new("radio-next")
                    .icon(IconName::SkipForward)
                    .ghost()
                    .disabled(!can_step)
                    .tooltip("Next track")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.radio.radio.update(cx, |radio, cx| radio.next(cx));
                    })),
            )
            .child(div().flex_1())
            .child(
                Icon::new(if volume == 0. {
                    IconName::VolumeX
                } else {
                    IconName::Volume2
                })
                .small()
                .text_color(theme.muted_foreground),
            )
            .child(
                div()
                    .id("radio-volume")
                    .w(px(110.))
                    .tooltip(|window, cx| Tooltip::new("Volume").build(window, cx))
                    .tooltip_show_delay(crate::TOOLTIP_DELAY)
                    .child(Slider::new(&self.radio.volume).accessibility_label("Radio volume")),
            );
        // One line, always there, so nothing under it moves: where the
        // track is in the playlist, what is happening, or what went wrong.
        let (line, busy, failed) = match status {
            Status::Failed => (error.unwrap_or_else(|| "Stopped".to_string()), false, true),
            Status::Loading => ("Opening the track…".to_string(), true, false),
            Status::Buffering => ("Buffering…".to_string(), true, false),
            Status::Paused => (
                place.map_or("Paused".to_string(), |place| format!("{place} · Paused")),
                false,
                false,
            ),
            Status::Playing => (place.unwrap_or_else(|| "Playing".to_string()), false, false),
            Status::Off => (place.unwrap_or_default(), false, false),
        };
        let status_line = h_flex()
            .id("radio-status")
            .h(px(16.))
            .gap_1p5()
            .items_center()
            .text_xs()
            .text_color(if failed {
                theme.danger
            } else {
                theme.muted_foreground
            })
            .when(busy, |el| {
                el.child(Spinner::new().xsmall().color(theme.muted_foreground))
            })
            .when(failed, |el| {
                el.child(Icon::new(IconName::TriangleAlert).xsmall())
            })
            .child(div().min_w_0().truncate().child(line.clone()))
            .when(failed, |el| {
                el.tooltip(move |window, cx| Tooltip::new(line.clone()).build(window, cx))
                    .tooltip_show_delay(crate::TOOLTIP_DELAY)
            });
        let full_title = SharedString::from(title.clone());
        v_flex()
            .flex_none()
            .px_4()
            .pt_4()
            .pb_3()
            .gap_2()
            .border_b_1()
            .border_color(theme.border)
            .child(
                v_flex()
                    .id("radio-now")
                    .min_w_0()
                    .gap_0p5()
                    .tooltip(move |window, cx| Tooltip::new(full_title.clone()).build(window, cx))
                    .tooltip_show_delay(crate::TOOLTIP_DELAY)
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if now.is_some() {
                                theme.foreground
                            } else {
                                theme.muted_foreground
                            })
                            .child(title),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .h(px(16.))
                            .truncate()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(subtitle),
                    ),
            )
            .child(v_flex().gap_0p5().child(progress).child(times))
            .child(controls)
            .child(status_line)
            .into_any_element()
    }

    /// The playlist: each link's title, then its tracks.
    fn render_radio_playlist(
        &self,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        /// A link as the list shows it, read before the rows take `cx`.
        struct Shown {
            link: String,
            heading: String,
            count: Option<usize>,
            listed: bool,
            loading: bool,
            error: Option<String>,
            /// Each track, whether it is on (and the radio's status), why it
            /// failed.
            tracks: Vec<(Track, Option<Status>, Option<String>)>,
        }
        let radio = self.radio.radio.read(cx);
        let status = radio.status();
        let shown: Vec<Shown> = radio
            .sources()
            .iter()
            .map(|source| {
                let tracks = source.listing.as_ref().map(|l| l.tracks.as_slice());
                Shown {
                    link: source.link.clone(),
                    heading: match &source.listing {
                        Some(listing) => listing.title.clone(),
                        None => source.link.clone(),
                    },
                    count: tracks.map(<[Track]>::len),
                    listed: source.listing.is_some(),
                    loading: source.loading,
                    error: source.error.clone(),
                    tracks: tracks
                        .unwrap_or_default()
                        .iter()
                        .map(|track| {
                            (
                                track.clone(),
                                radio.is_now(&source.link, track).then_some(status),
                                radio.failure(track).map(str::to_string),
                            )
                        })
                        .collect(),
                }
            })
            .collect();
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut number = 0;
        for (source_ix, source) in shown.into_iter().enumerate() {
            let link = SharedString::from(source.link.clone());
            rows.push(
                h_flex()
                    .id(("radio-source", source_ix))
                    .px_3()
                    .pt_3()
                    .pb_1()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .tooltip(move |window, cx| Tooltip::new(link.clone()).build(window, cx))
                    .tooltip_show_delay(crate::TOOLTIP_DELAY)
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(source.heading),
                    )
                    .when_some(source.count, |el, count| {
                        el.child(div().flex_none().child(format!(
                            "· {count} track{}",
                            if count == 1 { "" } else { "s" }
                        )))
                    })
                    .child(div().flex_1())
                    .when(source.loading, |el| {
                        el.child(Spinner::new().xsmall().color(theme.muted_foreground))
                    })
                    .into_any_element(),
            );
            if let Some(error) = &source.error {
                rows.push(
                    h_flex()
                        .px_3()
                        .pb_1()
                        .gap_1p5()
                        .items_start()
                        .text_xs()
                        .text_color(theme.danger)
                        .child(Icon::new(IconName::TriangleAlert).xsmall().mt(px(2.)))
                        .child(div().min_w_0().child(if source.listed {
                            format!("Could not list it again: {error}")
                        } else {
                            format!("Could not list it: {error}")
                        }))
                        .into_any_element(),
                );
            } else if !source.listed && source.loading {
                rows.push(
                    div()
                        .px_3()
                        .pb_1()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("Listing its tracks…")
                        .into_any_element(),
                );
            }
            for (track, on, failure) in source.tracks {
                number += 1;
                rows.push(radio_row(
                    number,
                    &source.link,
                    track,
                    on,
                    failure,
                    theme,
                    cx,
                ));
            }
        }
        div()
            .id("radio-playlist")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.radio.scroll)
            .child(v_flex().pb_3().children(rows))
            .into_any_element()
    }
}

/// Settings ▸ Radio, once this click is handled: opening the window reads
/// the app, which a click's listener is still updating (GPUI panics, and
/// inside AppKit's event handler the panic aborts).
fn open_radio_settings(cx: &mut Context<SuperGitApp>) {
    let app = cx.entity().downgrade();
    cx.defer(move |cx| {
        settings_window::open(app, Some(settings_window::Page::Radio), true, cx);
    });
}

/// A track of the playlist: its number (or what it is doing when it is
/// on), title and channel, length; a click plays it.
fn radio_row(
    number: usize,
    link: &str,
    track: Track,
    on: Option<Status>,
    failure: Option<String>,
    theme: &gpui_kit::component::Theme,
    cx: &mut Context<SuperGitApp>,
) -> AnyElement {
    let mark: AnyElement = match (on, &failure) {
        (Some(Status::Playing), _) => Icon::new(IconName::AudioLines)
            .small()
            .text_color(theme.blue)
            .into_any_element(),
        (Some(Status::Loading | Status::Buffering), _) => Spinner::new()
            .xsmall()
            .color(theme.muted_foreground)
            .into_any_element(),
        (Some(Status::Paused | Status::Off | Status::Failed), _) => Icon::new(IconName::Play)
            .xsmall()
            .text_color(theme.foreground)
            .into_any_element(),
        (None, Some(_)) => Icon::new(IconName::TriangleAlert)
            .xsmall()
            .text_color(theme.warning)
            .into_any_element(),
        (None, None) => div()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(number.to_string())
            .into_any_element(),
    };
    let tooltip = match &failure {
        Some(why) => format!("{}\nDid not play: {why}", track.title),
        None => track.title.clone(),
    };
    let (link, played) = (link.to_string(), track.clone());
    let track = &track;
    h_flex()
        .id(SharedString::from(format!("radio-track-{number}")))
        .px_3()
        .py_1p5()
        .gap_2()
        .items_center()
        .cursor_pointer()
        .when(on.is_some(), |el| el.bg(theme.list_active))
        .when(on.is_none(), |el| el.hover(|el| el.bg(theme.list_hover)))
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .tooltip_show_delay(crate::TOOLTIP_DELAY)
        .on_click(cx.listener(move |this, _, _, cx| {
            this.radio
                .radio
                .update(cx, |radio, cx| radio.play_track(&link, &played, cx));
        }))
        .child(
            div()
                .flex_none()
                .w(px(22.))
                .flex()
                .justify_end()
                .child(mark),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .when(on.is_some(), |el| el.font_weight(FontWeight::SEMIBOLD))
                        .text_color(if failure.is_some() && on.is_none() {
                            theme.muted_foreground
                        } else {
                            theme.foreground
                        })
                        .child(track.title.clone()),
                )
                .when_some(track.channel.clone(), |el, channel| {
                    el.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(channel),
                    )
                }),
        )
        .child(
            div()
                .flex_none()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(track.duration.map(clock).unwrap_or_default()),
        )
        .into_any_element()
}
