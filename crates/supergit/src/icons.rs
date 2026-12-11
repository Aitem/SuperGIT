//! SVG icons: the components' default set (search, chevrons, folders, the
//! input's clear button…) plus the few extra Lucide icons SuperGIT draws.
//! Embedding only these keeps the full 7 MB catalog out of the binary.
//!
//! The agents are drawn with their official marks (`assets/agents`, from
//! Simple Icons, CC0): Claude's, and OpenAI's for Codex. A repository is
//! drawn with Git's logo (`assets/git`, Simple Icons' drawing of the Git
//! Logo by Jason Long, CC BY 3.0).

use std::borrow::Cow;

use gpui_kit::assets::Assets;
use gpui_kit::component::Icon;
use gpui_kit::{AssetSource, SharedString, Styled as _, rgb};
use sg_agents::Provider;

const CLAUDE_MARK: &str = "agents/claude.svg";
const OPENAI_MARK: &str = "agents/openai.svg";
const GIT_MARK: &str = "git/git.svg";
const AGENT_MARKS: [(&str, &[u8]); 3] = [
    (
        CLAUDE_MARK,
        include_bytes!("../../../assets/agents/claude.svg"),
    ),
    (
        OPENAI_MARK,
        include_bytes!("../../../assets/agents/openai.svg"),
    ),
    (GIT_MARK, include_bytes!("../../../assets/git/git.svg")),
];

/// Git's orange.
const GIT_ORANGE: u32 = 0xF05032;

/// Git's logo in its orange: a repository (a project row in the sidebar).
pub fn git_mark() -> Icon {
    Icon::empty().path(GIT_MARK).text_color(rgb(GIT_ORANGE))
}

/// Claude's brand orange.
const CLAUDE_ORANGE: u32 = 0xD97757;

/// The agent a commit credits as co-author.
pub fn commit_provider(agent: sg_git::CommitAgent) -> Provider {
    match agent {
        sg_git::CommitAgent::Claude => Provider::Claude,
        sg_git::CommitAgent::Codex => Provider::Codex,
    }
}

/// An agent's mark in the color of the text around it (where the color
/// says something else, like a conversation's state).
pub fn agent_mark(provider: Provider) -> Icon {
    Icon::empty().path(match provider {
        Provider::Claude => CLAUDE_MARK,
        Provider::Codex => OPENAI_MARK,
    })
}

/// An agent's mark in its brand color: Claude orange; OpenAI's mark is
/// black or white, so it follows the text.
pub fn agent_icon(provider: Provider) -> Icon {
    match provider {
        Provider::Claude => agent_mark(provider).text_color(rgb(CLAUDE_ORANGE)),
        Provider::Codex => agent_mark(provider),
    }
}

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        List,
        ListTree,
        Tag,
        Rows2,
        Columns2,
        FileDiff,
        ChevronsUpDown,
        FolderGit2,
        Circle,
        // The Git bar's branch actions.
        ArrowDownToLine,
        ArrowUpFromLine,
        GitBranch,
        Trash,
        // The sidebar's rows: a question's signal, changed files, running
        // checks, the main checkout.
        CircleQuestionMark,
        Diff,
        Clock,
        House,
        // The History tab's scope (and the rail's History).
        GitGraph,
        GitCommitVertical,
        // The right rail's Pull requests and Issues.
        GitPullRequest,
        CircleDot,
        // Renaming an issue.
        Pencil,
        // An opened pull request's or issue's bar: linking it to the
        // worktree, asking the agent about it.
        Link,
        Unlink,
        MessageSquarePlus,
        // The radio: its player, its playlist and the rail's square.
        Music,
        ListMusic,
        AudioLines,
        SkipBack,
        SkipForward,
        Volume2,
        VolumeX,
        // The Files panel: its square, wrapping lines, Markdown's source,
        // a CSV file.
        Files,
        TextWrap,
        Code,
        Sheet,
        // A file's blame and versions in the Files panel.
        UserRoundPen,
        RotateCcwClock
    ]
);

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, svg)) = AGENT_MARKS.iter().find(|(mark, _)| *mark == path) {
            return Ok(Some(Cow::Borrowed(*svg)));
        }
        match ExtraIcons.load(path)? {
            Some(svg) => Ok(Some(svg)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        let mut paths = Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.extend(
            AGENT_MARKS
                .iter()
                .filter(|(mark, _)| mark.starts_with(path))
                .map(|(mark, _)| SharedString::from(*mark)),
        );
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::assets::IconName;

    #[test]
    fn icons_used_by_the_app_are_embedded() {
        for icon in [
            IconName::Search,
            IconName::List,
            IconName::ListTree,
            IconName::Tag,
            IconName::Rows2,
            IconName::Columns2,
            IconName::FileDiff,
            IconName::ChevronsUpDown,
            IconName::FolderGit2,
            IconName::ChevronRight,
            IconName::ChevronDown,
            IconName::Folder,
            IconName::FolderOpen,
            IconName::Ellipsis,
            IconName::Plus,
            IconName::ArrowUp,
            IconName::Square,
            // The chat: step marks, cards, the activity line, copy buttons.
            IconName::Check,
            IconName::Close,
            IconName::CircleX,
            IconName::CircleCheck,
            IconName::Circle,
            IconName::LoaderCircle,
            IconName::Loader,
            IconName::TriangleAlert,
            IconName::Map,
            IconName::Copy,
            // The Git bar's branch actions.
            IconName::RefreshCw,
            IconName::ArrowDownToLine,
            IconName::ArrowUpFromLine,
            IconName::GitBranch,
            IconName::Trash,
            // The sidebar's rows: signals, counts, checks, the main checkout.
            IconName::CircleQuestionMark,
            IconName::Diff,
            IconName::ArrowDown,
            IconName::Clock,
            IconName::House,
            // The History tab's scope.
            IconName::GitGraph,
            IconName::GitCommitVertical,
            // The right rail.
            IconName::GitPullRequest,
            IconName::CircleDot,
            // An opened pull request's or issue's bar.
            IconName::ChevronLeft,
            IconName::ChevronUp,
            // Renaming an issue.
            IconName::Pencil,
            // An opened pull request's or issue's bar.
            IconName::Link,
            IconName::Unlink,
            IconName::MessageSquarePlus,
            IconName::FolderGit2,
            IconName::CircleDot,
            // The radio.
            IconName::Music,
            IconName::ListMusic,
            IconName::AudioLines,
            IconName::Play,
            IconName::Pause,
            IconName::SkipBack,
            IconName::SkipForward,
            IconName::Volume2,
            IconName::VolumeX,
            IconName::Settings,
            // The Files panel.
            IconName::Files,
            IconName::TextWrap,
            IconName::Code,
            IconName::Sheet,
            IconName::UserRoundPen,
            IconName::RotateCcwClock,
            IconName::File,
            IconName::FileText,
            IconName::Eye,
            IconName::ExternalLink,
            // A file or folder Git ignores, in the Files panel's tree.
            IconName::EyeOff,
        ] {
            let path = icon.path();
            assert!(
                matches!(AppAssets.load(&path), Ok(Some(_))),
                "{path} is not embedded"
            );
        }
    }

    #[test]
    fn agent_marks_are_embedded_svgs() {
        for mark in [CLAUDE_MARK, OPENAI_MARK, GIT_MARK] {
            let svg = AppAssets.load(mark).unwrap().unwrap();
            assert!(svg.starts_with(b"<svg"), "{mark}");
        }
    }
}
