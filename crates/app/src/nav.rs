// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Screens and the back/forward history between them. No GPUI here: the
//! root view (`crate::ui::root`) owns a [`History`] and renders its current
//! [`Route`].

/// A work the app can open: one in the local library, or an entry that
/// is only on the tracker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WorkKey {
    /// A stored work, which may also be on the tracker.
    Local(domain::ids::WorkId),
    /// An entry of the user's tracker list with nothing on disk.
    Remote(tracker::sync::WorkKey),
}

/// Which kind of work a media switch shows. Every screen with one (the
/// library, discovery, and the home sections later) lists the tabs in
/// [`MediaKind::ALL`] order and opens on [`MediaKind::default`]: anime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MediaKind {
    /// Series to watch. The default tab.
    #[default]
    Anime,
    /// Books to read.
    Manga,
}

impl MediaKind {
    /// The tabs of a media switch, in display order.
    pub const ALL: [Self; 2] = [Self::Anime, Self::Manga];
}

/// A screen the app can show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Route {
    /// Home: the Spotlight, this week and what is new. The start screen.
    Home,
    /// The user's library.
    Library,
    /// Discover: the tracker's lists as a cover grid.
    Discover,
    /// The airing schedule: a week or a month of episodes.
    Schedule,
    /// The downloads: progress, seeding and what is done.
    Downloads,
    /// One work's detail page.
    Work(WorkKey),
    /// The manga reader, open on a work.
    Reader(WorkKey),
    /// Application settings.
    Settings,
    /// Tracker login. Shown when a login starts or a login link arrives.
    Login,
}

/// The current route with the routes behind and ahead of it, as in a web
/// browser: navigating somewhere new drops the forward history.
#[derive(Clone, Debug)]
pub struct History {
    back: Vec<Route>,
    current: Route,
    forward: Vec<Route>,
}

/// Entries kept behind the current one. Older ones are dropped.
pub const MAX_BACK: usize = 64;

impl Default for History {
    fn default() -> Self {
        Self::new(Route::Home)
    }
}

impl History {
    /// A history that starts at `start`.
    #[must_use]
    pub fn new(start: Route) -> Self {
        Self {
            back: Vec::new(),
            current: start,
            forward: Vec::new(),
        }
    }

    /// The route on screen.
    #[must_use]
    pub fn current(&self) -> Route {
        self.current
    }

    /// The route [`History::back`] would return to.
    #[must_use]
    pub fn previous(&self) -> Option<Route> {
        self.back.last().copied()
    }

    /// Goes to `route`. Returns false, and changes nothing, if it is
    /// already the current route.
    pub fn navigate(&mut self, route: Route) -> bool {
        if route == self.current {
            return false;
        }
        self.back.push(self.current);
        if self.back.len() > MAX_BACK {
            self.back.remove(0);
        }
        self.current = route;
        self.forward.clear();
        true
    }

    /// Goes back one step, if there is one.
    pub fn back(&mut self) -> bool {
        let Some(previous) = self.back.pop() else {
            return false;
        };
        self.forward.push(self.current);
        self.current = previous;
        true
    }

    /// Goes forward one step, if there is one.
    pub fn forward(&mut self) -> bool {
        let Some(next) = self.forward.pop() else {
            return false;
        };
        self.back.push(self.current);
        self.current = next;
        true
    }

    /// Whether [`History::back`] would move.
    #[must_use]
    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    /// Whether [`History::forward`] would move.
    #[must_use]
    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(non_snake_case)]
    fn WorkKey(n: u64) -> super::WorkKey {
        super::WorkKey::Local(domain::ids::WorkId::from_raw(i64::try_from(n).unwrap()))
    }

    #[test]
    fn anime_is_the_default_media_tab_and_comes_first() {
        assert_eq!(MediaKind::default(), MediaKind::Anime);
        assert_eq!(MediaKind::ALL, [MediaKind::Anime, MediaKind::Manga]);
    }

    #[test]
    fn home_is_the_start_screen() {
        assert_eq!(History::default().current(), Route::Home);
    }

    #[test]
    fn back_and_forward_walk_the_history() {
        let mut history = History::new(Route::Library);
        assert!(history.navigate(Route::Work(WorkKey(1))));
        assert!(history.navigate(Route::Reader(WorkKey(1))));
        assert!(history.back());
        assert_eq!(history.current(), Route::Work(WorkKey(1)));
        assert_eq!(history.previous(), Some(Route::Library));
        assert!(history.back());
        assert_eq!(history.current(), Route::Library);
        assert!(!history.back());
        assert!(history.forward());
        assert!(history.forward());
        assert_eq!(history.current(), Route::Reader(WorkKey(1)));
        assert!(!history.forward());
    }

    #[test]
    fn navigating_drops_the_forward_history() {
        let mut history = History::new(Route::Library);
        history.navigate(Route::Settings);
        history.back();
        assert!(history.can_go_forward());
        history.navigate(Route::Work(WorkKey(2)));
        assert!(!history.can_go_forward());
        assert!(history.back());
        assert_eq!(history.current(), Route::Library);
    }

    #[test]
    fn navigating_to_the_current_route_is_a_no_op() {
        let mut history = History::default();
        assert!(!history.navigate(Route::Home));
        assert!(!history.can_go_back());
    }

    #[test]
    fn the_back_stack_is_bounded() {
        let mut history = History::default();
        for i in 0..(MAX_BACK as u64 + 10) {
            history.navigate(Route::Work(WorkKey(i)));
        }
        let mut steps = 0;
        while history.back() {
            steps += 1;
        }
        assert_eq!(steps, MAX_BACK);
    }
}
