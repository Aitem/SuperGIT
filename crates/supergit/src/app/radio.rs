//! The radio in the window (`crate::radio` plays it), at the sidebar's foot
//! whatever project is open: the track on (its channel and playlist, or
//! what the radio is doing, and the time), its progress (click to seek),
//! Previous / Play-Pause / Next, the volume, and the playlist in a popover
//! (each link's tracks; click one to play it). What keeps it from playing
//! (no links, no mpv or yt-dlp) takes the player's place. The collapsed
//! sidebar's rail keeps a Play/Pause square at its foot.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::popover::Popover;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::spinner::Spinner;
use sg_radio::{Track, clock};

use super::*;
use crate::radio::{Radio, Status};

actions!(
    supergit,
    [
        ToggleRadioPlaylist,
        RadioPlayPause,
        RadioNextTrack,
        RadioPreviousTrack
    ]
);

/// The playlist popover's width.
const PLAYLIST_WIDTH: f32 = 360.;

/// The radio's part of the window.
pub(super) struct RadioView {
    pub(super) radio: Entity<Radio>,
    volume: Entity<SliderState>,
    /// The progress bar, for seeking with a click.
    bar: Rc<Cell<Bounds<Pixels>>>,
    /// The playlist's rows, scrolled to the track on when it opens.
    scroll: ScrollHandle,
    scroll_to_now: Rc<Cell<bool>>,
    /// The playlist popover shows.
    playlist_open: bool,
    /// The install command's selection (`cmd-c` copies it).
    hint_selection: gpui_kit::base::TextSelectionHandle,
    /// The radio's revision drawn last: the clock alone redraws only while
    /// the player shows.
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
                if revision != this.radio.revision || this.radio_player_shown() {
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
            scroll_to_now: Rc::new(Cell::new(false)),
            playlist_open: false,
            hint_selection,
            revision: 0,
        };
        (view, subscriptions)
    }

    /// Closes the playlist (the sidebar collapses: its trigger goes).
    pub(super) fn close_playlist(&mut self) {
        self.playlist_open = false;
    }
}

impl SuperGitApp {
    /// The player is on screen: the sidebar shows, not collapsed.
    pub(super) fn radio_player_shown(&self) -> bool {
        self.projects_visible() && !self.persisted.projects.collapsed
    }

    /// The playlist popover opens or closes; opening wants the radio (its
    /// links listed) and scrolls to the track on.
    fn set_radio_playlist_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.radio.playlist_open == open {
            return;
        }
        self.radio.playlist_open = open;
        if open {
            self.radio.scroll_to_now.set(true);
            self.radio.radio.update(cx, |radio, cx| radio.activate(cx));
        }
        cx.notify();
    }

    /// View ▸ Radio ▸ Show or Hide Playlist: the popover over the player
    /// (the sidebar expands for it). Without links, Settings ▸ Radio.
    pub(super) fn toggle_radio_playlist(
        &mut self,
        _: &ToggleRadioPlaylist,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.projects_visible() {
            return;
        }
        let radio = self.radio.radio.read(cx);
        if radio.links().is_empty() {
            open_radio_settings(cx);
            return;
        }
        // Missing tools take the player's place: the sidebar shows why.
        let missing_tools = radio.tools().is_some_and(|tools| !tools.ready());
        let open = if self.persisted.projects.collapsed {
            self.persisted.projects.collapsed = false;
            self.queue_persist(cx);
            true
        } else {
            !self.radio.playlist_open
        };
        self.set_radio_playlist_open(open && !missing_tools, cx);
        cx.notify();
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
    /// failed|missing` shows the radio in that state, without mpv or yt-dlp;
    /// `SUPERGIT_DEBUG_RADIO_PLAYLIST=1` opens its playlist.
    #[cfg(feature = "screenshot")]
    pub(super) fn debug_radio(&mut self, cx: &mut Context<Self>) {
        if let Ok(state) = std::env::var("SUPERGIT_DEBUG_RADIO") {
            self.radio
                .radio
                .update(cx, |radio, cx| radio.debug(&state, cx));
        }
        if std::env::var_os("SUPERGIT_DEBUG_RADIO_PLAYLIST").is_some() {
            self.radio.playlist_open = true;
            self.radio.scroll_to_now.set(true);
        }
    }

    /// The collapsed sidebar's radio square: Play or Pause, the track
    /// beside it on hover; a badge while a track opens or after an error.
    /// Without links it opens Settings ▸ Radio.
    pub(super) fn render_radio_rail_square(
        &self,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use gpui_kit::component::Size;
        let radio = self.radio.radio.read(cx);
        let status = radio.status();
        let links = !radio.links().is_empty();
        let playing = matches!(
            status,
            Status::Playing | Status::Buffering | Status::Loading
        );
        let title = radio.now().map(|now| now.track.title.clone());
        let action = if playing {
            "Pause the radio"
        } else {
            "Play the radio"
        };
        let label = match (status, title) {
            _ if !links => "Radio: add YouTube links in Settings ▸ Radio".to_string(),
            (Status::Failed, _) => format!(
                "{action} · stopped: {}",
                radio.error().unwrap_or("an error")
            ),
            (_, Some(title)) => format!("{action} · {title}"),
            (_, None) => action.to_string(),
        };
        let icon = if !links {
            IconName::Music
        } else if playing {
            IconName::Pause
        } else {
            IconName::Play
        };
        let badge: Option<AnyElement> = match status {
            Status::Loading | Status::Buffering => Some(
                Spinner::new()
                    .with_size(px(10.))
                    .color(theme.muted_foreground)
                    .into_any_element(),
            ),
            Status::Failed => Some(
                Icon::new(IconName::TriangleAlert)
                    .with_size(px(10.))
                    .text_color(theme.danger)
                    .into_any_element(),
            ),
            _ => None,
        };
        let square = rail_square("rail-radio", theme.sidebar_border)
            .border_b_0()
            .border_t_1()
            .relative()
            .hover(|el| el.bg(theme.list_hover))
            .on_click(cx.listener(move |this, _, _, cx| {
                if links {
                    this.radio.radio.update(cx, |radio, cx| radio.toggle(cx));
                } else {
                    open_radio_settings(cx);
                }
            }))
            .child(
                Icon::new(icon)
                    .with_size(Size::Medium)
                    .text_color(if links {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    }),
            )
            .when_some(badge, |el, badge| {
                el.child(
                    div()
                        .absolute()
                        .right(px(7.))
                        .bottom(px(7.))
                        .size(px(14.))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(theme.sidebar)
                        .child(badge),
                )
            });
        rail_label(
            "rail-radio-label",
            label.into(),
            square,
            LabelSide::Right,
            theme,
        )
        .into_any_element()
    }

    /// The sidebar's foot: the radio's player, or what keeps it from
    /// playing.
    pub(super) fn render_radio_widget(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        if !self.radio.radio.read(cx).links().is_empty() {
            self.radio.radio.update(cx, |radio, cx| radio.show(cx));
        }
        let body = match self.radio_notice(&theme, cx) {
            Some(notice) => notice,
            None => self.render_radio_player(&theme, cx),
        };
        v_flex()
            .id("sidebar-radio")
            .flex_none()
            .w_full()
            .min_w_0()
            .border_t_1()
            .border_color(theme.sidebar_border)
            .child(body)
            .into_any_element()
    }

    /// What keeps the radio from playing at all: no links, no tools (once
    /// looked for: until then the player shows).
    fn radio_notice(
        &self,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let radio = self.radio.radio.read(cx);
        if radio.links().is_empty() {
            return Some(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .child(
                        Icon::new(IconName::Music)
                            .small()
                            .text_color(theme.muted_foreground),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child("Radio"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .truncate()
                                    .child("No playlist yet"),
                            ),
                    )
                    .child(
                        Button::new("radio-add-links")
                            .label("Add Links")
                            .small()
                            .outline()
                            .flex_none()
                            .tooltip("Add YouTube videos, playlists or mixes in Settings ▸ Radio")
                            .on_click(cx.listener(|_, _, _, cx| open_radio_settings(cx))),
                    )
                    .into_any_element(),
            );
        }
        let tools = radio.tools()?;
        if tools.ready() {
            return None;
        }
        let looking = radio.looking_for_tools();
        let missing = tools.missing().join(" and ");
        let mut detail = "mpv plays the sound, yt-dlp reads the YouTube links.".to_string();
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
            v_flex()
                .px_3()
                .py_2()
                .gap_1p5()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .small()
                                .text_color(theme.warning),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("Install {missing}")),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(detail),
                )
                // Selectable and copyable: a command to run elsewhere.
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
                .child(
                    h_flex()
                        .gap_2()
                        .child(crate::selectable::CopyButton::new(
                            "radio-copy-install",
                            hint,
                            "Copy the install command",
                        ))
                        .child(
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

    /// The track on, what the radio does, the time, the progress, the
    /// controls, the volume and the playlist. The same rows in every state,
    /// so nothing in the sidebar moves.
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
        let has_tracks = radio.track_count() > 0;
        let can_play = radio.can_play();
        let (title, about) = match &now {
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
                "Radio".to_string(),
                if has_tracks {
                    "Play starts the playlist's first track".to_string()
                } else {
                    "Play lists the playlist's tracks first".to_string()
                },
            ),
        };
        // One line, always there: what is happening or went wrong, else
        // where the track comes from.
        let (line, busy, failed) = match status {
            Status::Failed => (radio.error().unwrap_or("Stopped").to_string(), false, true),
            Status::Loading if radio.tools().is_none() => {
                ("Looking for mpv and yt-dlp…".to_string(), true, false)
            }
            Status::Loading if now.is_none() => {
                ("Listing the playlist's tracks…".to_string(), true, false)
            }
            Status::Loading => ("Opening the track…".to_string(), true, false),
            Status::Buffering => ("Buffering…".to_string(), true, false),
            Status::Playing | Status::Paused | Status::Off => (about, false, false),
        };
        let on =
            now.is_some() && matches!(status, Status::Playing | Status::Paused | Status::Buffering);
        let time = on.then(|| match duration {
            Some(duration) => format!("{} / {}", clock(position), clock(duration)),
            None => format!("{} · Live", clock(position)),
        });
        let volume = radio.volume();
        let fraction = match (duration, on) {
            (Some(duration), true) if duration > 0. => (position / duration).clamp(0., 1.),
            _ => 0.,
        };
        let seekable = duration.is_some() && matches!(status, Status::Playing | Status::Paused);
        let bounds = self.radio.bar.clone();
        let progress = div()
            .id("radio-progress")
            .relative()
            .w_full()
            .h(px(12.))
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
            .child(div().flex_1().min_w_0().truncate().child(line.clone()))
            .when_some(time, |el, time| {
                el.child(
                    div()
                        .flex_none()
                        .text_color(theme.muted_foreground)
                        .child(time),
                )
            })
            .when(failed, |el| {
                el.tooltip(move |window, cx| Tooltip::new(line.clone()).build(window, cx))
                    .tooltip_show_delay(crate::TOOLTIP_DELAY)
            });
        let playing = matches!(
            status,
            Status::Playing | Status::Buffering | Status::Loading
        );
        let controls = h_flex()
            .gap_1()
            .items_center()
            .child(
                Button::new("radio-previous")
                    .icon(IconName::SkipBack)
                    .small()
                    .ghost()
                    .disabled(!has_tracks)
                    .tooltip("Previous track, or this one from its start")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.radio.radio.update(cx, |radio, cx| radio.previous(cx));
                    })),
            )
            .child(
                Button::new("radio-play")
                    .icon(if playing {
                        IconName::Pause
                    } else {
                        IconName::Play
                    })
                    .primary()
                    .rounded_full()
                    .disabled(!can_play)
                    .tooltip(match status {
                        Status::Playing | Status::Buffering | Status::Loading => "Pause",
                        Status::Paused => "Go on playing",
                        Status::Off | Status::Failed if can_play => "Play the radio",
                        _ => "Nothing to play: add links in Settings ▸ Radio",
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.radio.radio.update(cx, |radio, cx| radio.toggle(cx));
                    })),
            )
            .child(
                Button::new("radio-next")
                    .icon(IconName::SkipForward)
                    .small()
                    .ghost()
                    .disabled(!has_tracks)
                    .tooltip("Next track")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.radio.radio.update(cx, |radio, cx| radio.next(cx));
                    })),
            )
            .child(div().flex_1().min_w_2())
            .child(
                Icon::new(if volume == 0. {
                    IconName::VolumeX
                } else {
                    IconName::Volume2
                })
                .small()
                .flex_none()
                .text_color(theme.muted_foreground),
            )
            .child(
                div()
                    .id("radio-volume")
                    .w(px(80.))
                    .min_w(px(32.))
                    .tooltip(|window, cx| Tooltip::new("Volume").build(window, cx))
                    .tooltip_show_delay(crate::TOOLTIP_DELAY)
                    .child(Slider::new(&self.radio.volume).accessibility_label("Radio volume")),
            )
            .child(self.render_radio_playlist_button(cx));
        let full_title = SharedString::from(title.clone());
        v_flex()
            .px_3()
            .pt_2p5()
            .pb_2()
            .gap_1()
            .child(
                v_flex()
                    .id("radio-now")
                    .min_w_0()
                    .tooltip(move |window, cx| Tooltip::new(full_title.clone()).build(window, cx))
                    .tooltip_show_delay(crate::TOOLTIP_DELAY)
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if now.is_some() {
                                theme.foreground
                            } else {
                                theme.muted_foreground
                            })
                            .child(title),
                    )
                    .child(status_line),
            )
            .child(progress)
            .child(controls)
            .into_any_element()
    }

    /// The playlist's button and its popover, above the player.
    fn render_radio_playlist_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let app = cx.entity().downgrade();
        let radio = self.radio.radio.clone();
        let scroll = self.radio.scroll.clone();
        let scroll_to_now = self.radio.scroll_to_now.clone();
        let on_change = app.clone();
        let open = self.radio.playlist_open;
        Popover::new("radio-playlist")
            .anchor(Anchor::BottomRight)
            .open(open)
            .on_open_change(move |open, _, cx| {
                let open = *open;
                on_change
                    .update(cx, |this, cx| this.set_radio_playlist_open(open, cx))
                    .ok();
            })
            .trigger(
                Button::new("radio-playlist-button")
                    .icon(IconName::ListMusic)
                    .small()
                    .ghost()
                    .flex_none()
                    .selected(open)
                    .tooltip(if open {
                        "Hide the playlist"
                    } else {
                        "Show the playlist: each link's tracks"
                    }),
            )
            .p_0()
            .overflow_hidden()
            .content(move |_, window, cx| {
                radio_playlist(&radio, &scroll, &scroll_to_now, &app, window, cx)
            })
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

/// The playlist popover: a bar (Reload, Settings), then each link's title
/// and its tracks.
fn radio_playlist(
    radio: &Entity<Radio>,
    scroll: &ScrollHandle,
    scroll_to_now: &Cell<bool>,
    app: &WeakEntity<SuperGitApp>,
    window: &Window,
    cx: &App,
) -> AnyElement {
    /// A link as the list shows it, read before the rows are built.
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
    let theme = cx.theme().clone();
    let state = radio.read(cx);
    let status = state.status();
    let listing = state.listing();
    let total = state.track_count();
    let tools_ready = state.tools().is_some_and(sg_radio::Tools::ready);
    let shown: Vec<Shown> = state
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
                            state.is_now(&source.link, track).then_some(status),
                            state.failure(track).map(str::to_string),
                        )
                    })
                    .collect(),
            }
        })
        .collect();
    let bar = toolbar(&theme)
        .gap_2()
        .child(
            Icon::new(IconName::ListMusic)
                .small()
                .text_color(theme.muted_foreground),
        )
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child("Playlist"),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(format!(
                    "{total} track{}",
                    if total == 1 { "" } else { "s" }
                )),
        )
        .child(div().flex_1())
        .child({
            let radio = radio.clone();
            Button::new("radio-reload")
                .icon(IconName::RefreshCw)
                .small()
                .ghost()
                .loading(listing)
                .disabled(!tools_ready || listing)
                .tooltip(if !tools_ready {
                    "yt-dlp lists the links: install it first"
                } else if listing {
                    "Listing the links' tracks…"
                } else {
                    "List the links' tracks again from YouTube"
                })
                .on_click(move |_, _, cx| radio.update(cx, |radio, cx| radio.reload(cx)))
        })
        .child({
            let app = app.clone();
            Button::new("radio-edit")
                .icon(IconName::Settings)
                .small()
                .ghost()
                .tooltip("Edit the playlist in Settings")
                .on_click(move |_, _, cx| {
                    let app = app.clone();
                    app.update(cx, |this, cx| this.set_radio_playlist_open(false, cx))
                        .ok();
                    cx.defer(move |cx| {
                        settings_window::open(app, Some(settings_window::Page::Radio), true, cx);
                    });
                })
        });
    let mut rows: Vec<AnyElement> = Vec::new();
    let mut now_row = None;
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
        } else if !source.listed {
            rows.push(
                div()
                    .px_3()
                    .pb_1()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(if source.loading {
                        "Listing its tracks…"
                    } else {
                        "Not listed yet"
                    })
                    .into_any_element(),
            );
        }
        for (track, on, failure) in source.tracks {
            number += 1;
            if on.is_some() {
                now_row = Some(rows.len());
            }
            rows.push(radio_row(
                number,
                &source.link,
                track,
                on,
                failure,
                radio,
                &theme,
            ));
        }
    }
    if scroll_to_now.take()
        && let Some(row) = now_row
    {
        scroll.scroll_to_item(row);
    }
    let height = (zoom::units(window.viewport_size().height) - 240.).clamp(160., 480.);
    v_flex()
        .w(px(PLAYLIST_WIDTH))
        .child(bar)
        .child(
            div()
                .id("radio-playlist")
                .max_h(px(height))
                .overflow_y_scroll()
                .track_scroll(scroll)
                .pb_2()
                .children(rows),
        )
        .into_any_element()
}

/// A track of the playlist: its number (or what it is doing when it is
/// on), title and channel, length; a click plays it.
fn radio_row(
    number: usize,
    link: &str,
    track: Track,
    on: Option<Status>,
    failure: Option<String>,
    radio: &Entity<Radio>,
    theme: &gpui_kit::component::Theme,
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
    let (link, played, radio) = (link.to_string(), track.clone(), radio.clone());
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
        .on_click(move |_, _, cx| {
            radio.update(cx, |radio, cx| radio.play_track(&link, &played, cx));
        })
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
