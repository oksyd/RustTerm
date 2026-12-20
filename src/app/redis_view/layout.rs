//! The user's choices survive temporary width and height constraints.
//! Only the resolved frame decides which panes are drawn and accept input.
use super::{
    BROWSER_MIN_WIDTH, RedisView,
    dock::{HANDLE, HEADER, STRIP},
    operations::Section,
};
use crate::app::data_workspace::Sidebar;
use gpui::{Pixels, Point};

pub(super) const DIVIDER_WIDTH: f32 = 5.;
const MIN_BROWSER: f32 = 224.;
const MIN_KEY: f32 = 222.;
const MIN_TOOL: f32 = 145.;

#[derive(Clone, Copy)]
pub(super) enum Resize {
    Browser { origin: Pixels, width: f32 },
    Tool { origin: Pixels, height: f32 },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Layout {
    Browser,
    Detail,
    Split,
}

/// When height is scarce, keep the area the user is working in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Priority {
    Document,
    Tool,
    Maximized,
}

#[derive(Clone, Copy)]
pub(super) enum Placement {
    Collapsed,
    Split(f32),
    Full,
}

pub(super) struct Workspace {
    pub size: (f32, f32),
    sidebar: Sidebar,
    browser_width: Option<f32>,
    tool_height: Option<f32>,
    priority: Priority,
    selected: Section,
    pub resizing: Option<Resize>,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            size: (0., 0.),
            sidebar: Sidebar::with_document(),
            browser_width: None,
            tool_height: None,
            priority: Priority::Document,
            selected: Section::Keys,
            resizing: None,
        }
    }
}

impl Workspace {
    pub fn compact(&self) -> bool {
        self.size.0 < BROWSER_MIN_WIDTH
    }

    pub fn set_browser(&mut self, open: bool) {
        self.sidebar.set_open(open, self.compact());
    }

    pub fn show_content(&mut self) {
        self.sidebar.show_document();
    }

    pub fn prefers_browser(&self) -> bool {
        self.sidebar.visible(true)
    }

    fn columns(&self, has_document: bool) -> Layout {
        if self.compact() {
            if self.prefers_browser() || (!has_document && self.selected == Section::Keys) {
                Layout::Browser
            } else {
                Layout::Detail
            }
        } else if self.sidebar.visible(false) {
            Layout::Split
        } else {
            Layout::Detail
        }
    }

    fn limit_width(&self, width: f32) -> f32 {
        let max =
            (self.size.0 - DIVIDER_WIDTH - RedisView::MINIMUM_SIZE.0).clamp(MIN_BROWSER, 480.);
        width.clamp(MIN_BROWSER, max)
    }

    fn browser_width(&self) -> f32 {
        let automatic = (self.size.0 - DIVIDER_WIDTH - 520.).min(322.);
        self.limit_width(self.browser_width.unwrap_or(automatic))
    }

    pub fn select(&mut self, section: Section) {
        self.selected = section;
        self.priority = match section {
            Section::Keys => Priority::Document,
            _ if self.maximized() => Priority::Maximized,
            _ => Priority::Tool,
        };
        self.show_content();
    }

    pub fn selected(&self) -> Section {
        self.selected
    }

    pub fn prefer_key(&mut self) {
        self.priority = Priority::Document;
    }

    pub fn prefer_tool(&mut self) {
        if !self.maximized() && self.selected != Section::Keys {
            self.priority = Priority::Tool;
        }
    }

    pub fn maximized(&self) -> bool {
        self.priority == Priority::Maximized
    }

    pub fn toggle_maximized(&mut self) {
        self.priority = if self.maximized() {
            Priority::Tool
        } else {
            Priority::Maximized
        };
    }

    fn content_height(&self) -> f32 {
        (self.size.1 - HEADER - STRIP).max(0.)
    }

    fn split_room(&self, has_document: bool) -> Option<f32> {
        let limit = self.content_height() - HANDLE - MIN_KEY;
        (has_document && limit >= MIN_TOOL).then_some(limit)
    }

    fn placement(&self, has_document: bool) -> Placement {
        if self.selected == Section::Keys || self.columns(has_document) == Layout::Browser {
            return Placement::Collapsed;
        }
        if self.maximized() || !has_document {
            return Placement::Full;
        }
        match self.split_room(has_document) {
            Some(limit) => {
                let preferred = self
                    .tool_height
                    .unwrap_or_else(|| (self.size.1 * 0.24).min(260.));
                Placement::Split(preferred.clamp(MIN_TOOL, limit))
            }
            None if self.priority == Priority::Document => Placement::Collapsed,
            None => Placement::Full,
        }
    }

    pub fn resize(&mut self, position: Point<Pixels>, has_document: bool) -> bool {
        match self.resizing {
            Some(Resize::Browser { origin, width }) => {
                let next = self.limit_width(width + f32::from(position.x - origin));
                if (self.browser_width() - next).abs() <= 0.5 {
                    return false;
                }
                self.browser_width = Some(next);
            }
            Some(Resize::Tool { origin, height }) => {
                let Some(max) = self.split_room(has_document) else {
                    return false;
                };
                let next = (height + f32::from(origin - position.y)).clamp(MIN_TOOL, max);
                if self.tool_height == Some(next) {
                    return false;
                }
                self.tool_height = Some(next);
            }
            None => return false,
        }
        true
    }

    pub fn start_resize(&mut self, drag: Resize, reset: bool) {
        self.resizing = (!reset).then_some(drag);
        if reset {
            match drag {
                Resize::Browser { .. } => self.browser_width = None,
                Resize::Tool { .. } => self.tool_height = None,
            }
        }
    }
}

impl RedisView {
    pub(super) fn layout(&self) -> Layout {
        self.workspace.columns(self.doc.open())
    }

    pub(super) fn compact(&self) -> bool {
        self.workspace.compact()
    }

    pub(super) fn browser_width(&self) -> f32 {
        self.workspace.browser_width()
    }

    pub(super) fn detail_width(&self) -> f32 {
        self.workspace.size.0
            - if self.layout() == Layout::Split {
                self.browser_width() + DIVIDER_WIDTH
            } else {
                0.
            }
    }

    pub(super) fn wide_detail(&self) -> bool {
        self.detail_width() >= 600.
    }

    pub(super) fn compact_detail(&self) -> bool {
        self.detail_width() < 440.
    }

    pub(super) fn can_split_tools(&self) -> bool {
        self.workspace.split_room(self.doc.open()).is_some()
    }

    pub(super) fn tool_placement(&self) -> Placement {
        self.workspace.placement(self.doc.open())
    }

    pub(super) fn tool_visible(&self) -> bool {
        !matches!(self.tool_placement(), Placement::Collapsed)
    }

    pub(super) fn key_pane_visible(&self) -> bool {
        self.layout() != Layout::Browser && !matches!(self.tool_placement(), Placement::Full)
    }

    pub(super) fn tool_height(&self) -> f32 {
        match self.tool_placement() {
            Placement::Collapsed => 0.,
            Placement::Split(height) => height,
            Placement::Full => self.workspace.content_height(),
        }
    }

    pub(super) fn key_pane_height(&self) -> f32 {
        let height = self.workspace.content_height();
        match self.tool_placement() {
            Placement::Collapsed => height,
            Placement::Split(tool) => height - HANDLE - tool,
            Placement::Full => 0.,
        }
    }
}
