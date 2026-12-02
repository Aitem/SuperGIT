//! Lists that open one item in their place (Pull requests, Issues): the
//! item replaces the list in the review panel, and a bar over it leads back
//! to the list (`ReviewBack`) or steps to the item's neighbours in it.

use super::*;

/// `ReviewBack`'s keys as tooltips write them: the browsers' Back
/// (`cmd-[` on macOS, as in Safari and Finder; GNOME's `alt-left`).
pub(crate) const BACK_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-["
} else {
    "alt-left"
};

/// Where the opened item sits in the list it was opened from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Neighbors {
    /// Its place (from 1) and the list's length; `None` when the list does
    /// not show it (another scope or search, a link from elsewhere).
    pub(super) position: Option<(usize, usize)>,
    pub(super) previous: Option<u64>,
    pub(super) next: Option<u64>,
}

impl Neighbors {
    /// `opened` among the list's `numbers`, in their order.
    pub(super) fn of(numbers: &[u64], opened: u64) -> Self {
        let Some(ix) = numbers.iter().position(|n| *n == opened) else {
            return Self::default();
        };
        Self {
            position: Some((ix + 1, numbers.len())),
            previous: ix.checked_sub(1).map(|ix| numbers[ix]),
            next: numbers.get(ix + 1).copied(),
        }
    }
}

/// What the bar names: the list it leads back to and what it lists.
pub(super) struct DrillBar {
    /// Element ids start with it (`pr`, `issue`).
    pub(super) id: &'static str,
    /// The list, as the back button says it ("Pull requests").
    pub(super) list: &'static str,
    /// One of its items ("pull request").
    pub(super) item: &'static str,
    pub(super) neighbors: Neighbors,
}

impl SuperGitApp {
    /// The bar over an opened item: back to the list at its left, the
    /// item's place in the list and the steps to its neighbours at the
    /// right edge (they stay put while the place's text changes).
    pub(super) fn render_drill_bar(
        &self,
        bar: DrillBar,
        back: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        step: impl Fn(&mut Self, u64, &mut Context<Self>) + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let DrillBar {
            id,
            list,
            item,
            neighbors,
        } = bar;
        let unlisted = format!("This {item} is not in the list: go back to pick another");
        let arrow = |direction: &'static str,
                     icon: IconName,
                     target: Option<u64>,
                     edge: &str,
                     cx: &mut Context<Self>| {
            let step = step.clone();
            Button::new(SharedString::from(format!("{id}-{direction}")))
                .icon(icon)
                .xsmall()
                .ghost()
                .disabled(target.is_none())
                .tooltip(match (target, neighbors.position) {
                    (Some(number), _) => {
                        format!("Show the {direction} {item} in the list: #{number}")
                    }
                    (None, Some(_)) => format!("This is the {edge} {item} in the list"),
                    (None, None) => unlisted.clone(),
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(number) = target {
                        step(this, number, cx);
                    }
                }))
        };
        let previous = arrow(
            "previous",
            IconName::ChevronUp,
            neighbors.previous,
            "first",
            cx,
        );
        let next = arrow("next", IconName::ChevronDown, neighbors.next, "last", cx);
        toolbar(&theme)
            .gap_1()
            .child(
                Button::new(SharedString::from(format!("{id}-back")))
                    .icon(IconName::ChevronLeft)
                    .label(list)
                    .small()
                    .ghost()
                    .tooltip(format!("Back to the list ({BACK_KEYS})"))
                    .on_click(cx.listener(move |this, _, _, cx| back(this, cx))),
            )
            .child(div().flex_1())
            .when_some(neighbors.position, |el, (place, total)| {
                el.child(
                    div()
                        .flex_none()
                        .px_1()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!("{place} of {total}")),
                )
            })
            .child(previous)
            .child(next)
            .into_any_element()
    }

    /// `ReviewBack`: the opened pull request or issue goes, its list shows.
    pub(super) fn review_back(&mut self, _: &ReviewBack, _: &mut Window, cx: &mut Context<Self>) {
        if !self.review_shown() {
            return;
        }
        match self.tab {
            ReviewTab::PullRequests => self.close_pr(cx),
            ReviewTab::Issues => self.close_issue(cx),
            ReviewTab::History | ReviewTab::Changes | ReviewTab::Radio | ReviewTab::Files => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Neighbors;

    #[test]
    fn neighbors_follow_the_list_order() {
        let list = [9, 7, 4];
        assert_eq!(
            Neighbors::of(&list, 7),
            Neighbors {
                position: Some((2, 3)),
                previous: Some(9),
                next: Some(4),
            }
        );
        let first = Neighbors::of(&list, 9);
        assert_eq!((first.previous, first.next), (None, Some(7)));
        let last = Neighbors::of(&list, 4);
        assert_eq!((last.position, last.next), (Some((3, 3)), None));
        assert_eq!(Neighbors::of(&list, 5), Neighbors::default());
    }
}
