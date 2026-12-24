//! Realigning by hand: choosing two lines (`a`, or `:align L R`) and pinning
//! them side by side. The comparison itself is `mydiff_core::align`.

use mydiff_core::RowKind;
use mydiff_core::align::conflicts;

use crate::app::{Action, App, Pane};
use crate::cmdline::Message;

/// Two line numbers that sit side by side: (left, right).
pub type Pin = (usize, usize);

/// Choosing the two lines. The cursor is in the active pane, so searches look
/// for the line there too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pick {
    /// Line number under the cursor, in the active pane.
    pub line: usize,
    /// The line already chosen, in the other pane.
    pub chosen: Option<usize>,
    /// Active pane when choosing started; Esc goes back to it.
    origin: Pane,
}

impl App {
    /// `a`: start choosing, or choose the line under the cursor.
    pub(crate) fn pick_start_or_choose(&mut self) {
        if self.pick.is_some() {
            self.pick_choose();
            return;
        }
        self.show_help = false;
        let from = self
            .current_change
            .map_or(self.top, |i| self.change_lines[i]);
        match self.line_near(self.focus, from) {
            Some(line) => {
                self.pick = Some(Pick {
                    line,
                    chosen: None,
                    origin: self.focus,
                });
            }
            None => {
                self.message = Some(Message::error(format!(
                    "Nothing to align: the {} side is empty",
                    self.focus.name()
                )));
            }
        }
    }

    /// Enter: the first line moves on to the other pane, the second one pins both.
    pub(crate) fn pick_choose(&mut self) {
        let Some(pick) = self.pick else {
            return;
        };
        if self.is_ignored(self.focus, pick.line) {
            self.message = Some(Message::error(ignored_message(self.focus, pick.line)));
            return;
        }
        let Some(chosen) = pick.chosen else {
            let row = self.row_of(self.focus, pick.line).unwrap_or(0);
            let other = self.focus.other();
            let near = self.display_line(row).unwrap_or(self.top);
            let Some(line) = self.line_near(other, near) else {
                self.message = Some(Message::error(format!(
                    "Nothing to align: the {} side is empty",
                    other.name()
                )));
                return;
            };
            self.pick = Some(Pick {
                line,
                chosen: Some(pick.line),
                ..pick
            });
            self.set_focus(other);
            self.show_cursor();
            return;
        };
        let pin = match self.focus {
            Pane::Left => (pick.line, chosen),
            Pane::Right => (chosen, pick.line),
        };
        self.pick_cancel();
        self.pin(pin);
    }

    /// Esc: stop choosing. Returns whether there was anything to stop.
    pub(crate) fn pick_cancel(&mut self) -> bool {
        let Some(pick) = self.pick.take() else {
            return false;
        };
        self.set_focus(pick.origin);
        true
    }

    /// Move the cursor for a key that otherwise scrolls. Returns whether it did.
    pub(crate) fn pick_move(&mut self, action: Action) -> bool {
        let Some(pick) = self.pick else {
            return false;
        };
        let line = match action {
            Action::Up(n) => pick.line.saturating_sub(n),
            Action::Down(n) => pick.line + n,
            Action::PageUp => pick.line.saturating_sub(self.page()),
            Action::PageDown => pick.line + self.page(),
            Action::Top => 1,
            Action::Bottom => usize::MAX,
            _ => return false,
        };
        self.search.current = None;
        self.set_cursor(line.clamp(1, self.line_count(self.focus)));
        true
    }

    /// After a jump to `row` (`]c`, a search) put the cursor there.
    pub(crate) fn pick_follow(&mut self, row: usize) {
        let from = self.lines.partition_point(|dl| dl.row < row);
        if let Some(line) = self.line_near(self.focus, from)
            && let Some(pick) = &mut self.pick
        {
            pick.line = line;
        }
    }

    /// Change the pane being chosen from. With one line chosen already, this
    /// goes back to choosing that one again.
    pub(crate) fn pick_switch(&mut self, to: Pane) {
        if to == self.focus {
            return;
        }
        let from = self.pick.map(|p| p.line);
        let near = from
            .and_then(|line| self.row_of(self.focus, line))
            .and_then(|row| self.display_line(row))
            .unwrap_or(self.top);
        let chosen = self.pick.and_then(|p| p.chosen);
        if let Some(line) = chosen.or_else(|| self.line_near(to, near)) {
            self.set_focus(to);
            if let Some(pick) = &mut self.pick {
                pick.chosen = None;
            }
            self.set_cursor(line);
        }
    }

    /// `:align L R`.
    pub(crate) fn align_command(&mut self, pin: Pin) {
        for (pane, line) in [(Pane::Left, pin.0), (Pane::Right, pin.1)] {
            let count = self.line_count(pane);
            if !(1..=count).contains(&line) {
                self.message = Some(Message::error(format!(
                    "E16: Invalid range: no line {line} on the {} (1 to {count})",
                    pane.name()
                )));
                return;
            }
            if self.is_ignored(pane, line) {
                self.message = Some(Message::error(ignored_message(pane, line)));
                return;
            }
        }
        self.pick_cancel();
        self.pin(pin);
    }

    /// Pin two lines side by side. Older pins that contradict it give way.
    fn pin(&mut self, pin: Pin) {
        let old = &self.session.options.align;
        let mut pins: Vec<Pin> = old
            .iter()
            .copied()
            .filter(|&p| p != pin && !conflicts(p, pin))
            .collect();
        let replaced = old.iter().filter(|&&p| conflicts(p, pin)).count();
        pins.push(pin);
        self.set_pins(pins);
        if let Some(at) = self
            .row_of(Pane::Left, pin.0)
            .and_then(|row| self.lines.iter().position(|dl| dl.row == row))
        {
            self.scroll_into_view(at);
        }
        let note = match replaced {
            0 => String::new(),
            1 => ", replacing a pin it contradicts".to_owned(),
            n => format!(", replacing {n} pins it contradicts"),
        };
        self.message = Some(Message::info(format!(
            "aligned left {} with right {}{note}  (A undoes)",
            pin.0, pin.1
        )));
    }

    fn set_pins(&mut self, pins: Vec<Pin>) {
        let old = std::mem::replace(&mut self.session.options.align, pins);
        self.pin_history.push(old);
        self.recompute();
    }

    /// `A`: take back the last change to the pins.
    pub(crate) fn undo_align(&mut self) {
        self.message = Some(match self.pin_history.pop() {
            Some(pins) => {
                self.session.options.align = pins;
                self.recompute();
                Message::info("alignment undone")
            }
            None => Message::error("No alignment to undo"),
        });
    }

    /// `:noalign`: remove every pin.
    pub(crate) fn clear_align(&mut self) {
        let n = self.session.options.align.len();
        if n > 0 {
            self.set_pins(Vec::new());
        }
        self.message = Some(Message::info(match n {
            0 => "no lines are pinned".to_owned(),
            1 => "removed 1 pin  (A undoes)".to_owned(),
            n => format!("removed {n} pins  (A undoes)"),
        }));
    }

    /// Whether the user pinned the two lines of `row` together.
    pub fn is_pinned(&self, row: &mydiff_core::Row) -> bool {
        match (&row.left, &row.right) {
            (Some(l), Some(r)) => self.session.options.align.contains(&(l.number, r.number)),
            _ => false,
        }
    }

    /// What the status bar says while choosing.
    pub fn pick_prompt(&self) -> Option<String> {
        let pick = self.pick?;
        let (side, line) = (self.focus.name(), pick.line);
        Some(match pick.chosen {
            None => format!(
                "align {side} line {line} with…  j/k:move /:search Enter:choose Tab:other pane Esc:cancel"
            ),
            Some(chosen) => format!(
                "align {} line {chosen} with {side} line {line}?  j/k:move /:search Enter:align Tab:back Esc:cancel",
                self.focus.other().name()
            ),
        })
    }

    fn set_cursor(&mut self, line: usize) {
        if let Some(pick) = &mut self.pick {
            pick.line = line;
        }
        self.show_cursor();
    }

    fn show_cursor(&mut self) {
        let at = self
            .pick
            .and_then(|p| self.row_of(self.focus, p.line))
            .and_then(|row| self.display_line(row));
        if let Some(at) = at {
            self.scroll_into_view(at);
        }
    }

    /// Scroll as little as possible so display line `at` is on screen.
    fn scroll_into_view(&mut self, at: usize) {
        if at < self.top {
            self.top = at;
        } else if at >= self.top + self.viewport {
            self.top = at + 1 - self.viewport;
        }
        self.top = self.top.min(self.max_top());
        self.current_change = None;
    }

    fn row_of(&self, pane: Pane, line: usize) -> Option<usize> {
        self.diff
            .rows
            .iter()
            .position(|r| pane.line(r).is_some_and(|l| l.number == line))
    }

    fn line_count(&self, pane: Pane) -> usize {
        let last = self.diff.rows.iter().rev().find_map(|r| pane.line(r));
        last.map_or(0, |l| l.number)
    }

    /// The first of `pane`'s lines at or below display line `from`, else the last above it.
    fn line_near(&self, pane: Pane, from: usize) -> Option<usize> {
        let row = self.lines.get(from)?.row;
        let number = |r| pane.line(r).map(|l| l.number);
        self.diff.rows[row..]
            .iter()
            .find_map(number)
            .or_else(|| self.diff.rows[..row].iter().rev().find_map(number))
    }

    fn is_ignored(&self, pane: Pane, line: usize) -> bool {
        self.row_of(pane, line)
            .is_some_and(|row| self.diff.rows[row].kind == RowKind::Ignored)
    }
}

fn ignored_message(pane: Pane, line: usize) -> String {
    format!(
        "{} line {line} is ignored by the current options",
        pane.name()
    )
}

#[cfg(test)]
mod tests {
    use mydiff_core::DiffOptions;

    use super::*;
    use crate::app::{CHROME_ROWS, TextSession};
    use crate::cmdline::PromptKey;
    use crate::search::Direction;

    fn app(left: &str, right: &str) -> App {
        let mut app = App::new(TextSession {
            left_label: "l".into(),
            right_label: "r".into(),
            left: left.into(),
            right: right.into(),
            options: DiffOptions::default(),
        })
        .unwrap();
        app.update(Action::Resize {
            width: 80,
            height: 10 + CHROME_ROWS,
        });
        app
    }

    /// `fetch` became `download_report`; its old body lives on in a new function.
    fn moved_body() -> App {
        app(
            include_str!(
                "../../mydiff-core/tests/fixtures/text/align_pin_next_line_already_matches/left.txt"
            ),
            include_str!(
                "../../mydiff-core/tests/fixtures/text/align_pin_next_line_already_matches/right.txt"
            ),
        )
    }

    fn numbered(n: usize) -> String {
        (1..=n).map(|i| format!("line {i}\n")).collect()
    }

    fn pairs(app: &App) -> Vec<Pin> {
        let both = |r: &mydiff_core::Row| Some((r.left.as_ref()?.number, r.right.as_ref()?.number));
        app.diff.rows.iter().filter_map(both).collect()
    }

    fn type_line(app: &mut App, open: Action, text: &str) {
        app.update(open);
        for c in text.chars() {
            app.update(Action::Prompt(PromptKey::Char(c)));
        }
        app.update(Action::Prompt(PromptKey::Submit));
    }

    fn command(app: &mut App, line: &str) {
        type_line(app, Action::StartCommand, line);
    }

    fn message(app: &App) -> (&str, bool) {
        app.message
            .as_ref()
            .map_or(("", false), |m| (m.text.as_str(), m.error))
    }

    fn picking(app: &App) -> (Pane, usize, Option<usize>) {
        let p = app.pick.expect("choosing lines");
        (app.focus, p.line, p.chosen)
    }

    #[test]
    fn choosing_two_lines_realigns_the_whole_function() {
        let mut app = moved_body();
        assert_eq!(pairs(&app), [(2, 2), (3, 9), (4, 10), (5, 11)]);
        app.update(Action::Align);
        assert_eq!(picking(&app), (Pane::Left, 1, None));
        app.update(Action::Open);
        assert_eq!(picking(&app), (Pane::Right, 1, Some(1)));
        app.update(Action::Open);
        assert_eq!(pairs(&app), [(1, 1), (2, 2), (3, 3), (4, 4), (5, 5)]);
        assert_eq!(app.pick, None);
        assert_eq!(app.focus, Pane::Left, "back where choosing started");
        assert_eq!(
            message(&app),
            ("aligned left 1 with right 1  (A undoes)", false)
        );
    }

    #[test]
    fn choosing_may_start_in_the_right_pane() {
        let mut app = moved_body();
        app.update(Action::SwitchPane);
        app.update(Action::Align);
        app.update(Action::Down(2));
        app.update(Action::Align); // `a` chooses too
        app.update(Action::Up(9));
        app.update(Action::Down(2));
        app.update(Action::Align);
        assert_eq!(app.session.options.align, [(3, 3)]);
        assert_eq!(app.focus, Pane::Right);
    }

    #[test]
    fn cursor_moves_by_lines_and_the_view_follows() {
        let mut app = app(&numbered(50), &numbered(50));
        app.update(Action::Align);
        app.update(Action::Down(12));
        assert_eq!((picking(&app).1, app.top), (13, 3));
        app.update(Action::Up(1));
        assert_eq!((picking(&app).1, app.top), (12, 3), "still on screen");
        app.update(Action::Bottom);
        assert_eq!((picking(&app).1, app.top), (50, 40));
        app.update(Action::Down(1));
        assert_eq!(picking(&app).1, 50);
        app.update(Action::PageUp);
        assert_eq!(picking(&app).1, 41);
        app.update(Action::Top);
        assert_eq!((picking(&app).1, app.top), (1, 0));
        app.update(Action::Up(1));
        assert_eq!(picking(&app).1, 1);
        app.update(Action::PageDown);
        assert_eq!(picking(&app).1, 10);
    }

    #[test]
    fn cursor_starts_at_the_current_change() {
        let right = numbered(50).replace("line 30\n", "line thirty\n");
        let mut app = app(&numbered(50), &right);
        app.update(Action::NextChange);
        app.update(Action::Align);
        assert_eq!(picking(&app).1, 30);
    }

    #[test]
    fn searches_and_change_jumps_move_the_cursor() {
        let right = numbered(50).replace("line 30\n", "line thirty\n");
        let mut app = app(&numbered(50), &right);
        app.update(Action::Align);
        app.update(Action::NextChange);
        assert_eq!(picking(&app).1, 30);
        app.update(Action::Open);
        type_line(&mut app, Action::StartSearch(Direction::Forward), "line 44");
        assert_eq!(picking(&app), (Pane::Right, 44, Some(30)));
        app.update(Action::StartSearch(Direction::Backward));
        for c in "line 7".chars() {
            app.update(Action::Prompt(PromptKey::Char(c)));
        }
        assert_eq!(picking(&app).1, 7, "while typing");
        app.update(Action::Prompt(PromptKey::Cancel));
        assert_eq!(picking(&app).1, 44, "a cancelled search changes nothing");
    }

    #[test]
    fn switching_panes_changes_side_or_goes_back_to_the_first_line() {
        let mut app = moved_body();
        app.update(Action::Align);
        app.update(Action::Down(2));
        app.update(Action::SwitchPane);
        assert_eq!(picking(&app), (Pane::Right, 9, None), "same row");
        app.update(Action::Open);
        assert_eq!(picking(&app), (Pane::Left, 3, Some(9)));
        app.update(Action::Up(2));
        app.update(Action::FocusPane(Pane::Left));
        assert_eq!(picking(&app), (Pane::Left, 1, Some(9)), "already there");
        app.update(Action::FocusPane(Pane::Right));
        assert_eq!(picking(&app), (Pane::Right, 9, None), "choose again");
    }

    #[test]
    fn esc_stops_choosing_before_it_quits() {
        let mut app = moved_body();
        app.update(Action::Align);
        app.update(Action::Open);
        app.update(Action::Back);
        assert_eq!((app.pick, app.focus), (None, Pane::Left));
        assert!(!app.should_quit);
        app.update(Action::Back);
        assert!(app.should_quit);
    }

    #[test]
    fn undo_steps_back_through_pin_changes() {
        let mut app = moved_body();
        let unpinned = pairs(&app);
        command(&mut app, "align 1 1");
        command(&mut app, "align 5 11");
        command(&mut app, "noalign");
        assert_eq!(message(&app), ("removed 2 pins  (A undoes)", false));
        assert_eq!(pairs(&app), unpinned);
        app.update(Action::UndoAlign);
        assert_eq!(app.session.options.align, [(1, 1), (5, 11)]);
        app.update(Action::UndoAlign);
        assert_eq!(app.session.options.align, [(1, 1)]);
        app.update(Action::UndoAlign);
        assert_eq!(pairs(&app), unpinned);
        app.update(Action::UndoAlign);
        assert_eq!(message(&app), ("No alignment to undo", true));
    }

    #[test]
    fn a_new_pin_replaces_the_ones_it_contradicts() {
        let mut app = moved_body();
        command(&mut app, "align 1 8");
        command(&mut app, "align 5 11");
        command(&mut app, "align 3 3");
        assert_eq!(app.session.options.align, [(5, 11), (3, 3)]);
        assert_eq!(
            message(&app).0,
            "aligned left 3 with right 3, replacing a pin it contradicts  (A undoes)"
        );
        command(&mut app, "align 5 1");
        assert_eq!(app.session.options.align, [(5, 1)]);
        assert!(message(&app).0.contains("replacing 2 pins"));
        app.update(Action::UndoAlign);
        assert_eq!(app.session.options.align, [(5, 11), (3, 3)]);
    }

    #[test]
    fn pins_survive_option_toggles() {
        let mut app = moved_body();
        command(&mut app, "align 1 1");
        app.update(Action::CycleWhitespace);
        app.update(Action::ToggleBlankLines);
        app.update(Action::ToggleLayout);
        assert_eq!(pairs(&app)[..5], [(1, 1), (2, 2), (3, 3), (4, 4), (5, 5)]);
    }

    #[test]
    fn the_new_pair_is_scrolled_into_view() {
        let mut app = app(&numbered(100), &numbered(100));
        command(&mut app, "align 80 85");
        let at = app.lines.iter().position(|dl| {
            let row = &app.diff.rows[dl.row];
            row.left.as_ref().is_some_and(|l| l.number == 80)
        });
        assert!((app.top..app.top + app.viewport).contains(&at.unwrap()));
    }

    #[test]
    fn lines_that_cannot_be_aligned_are_explained() {
        let mut app = moved_body();
        command(&mut app, "align 6 1");
        assert_eq!(
            message(&app),
            ("E16: Invalid range: no line 6 on the left (1 to 5)", true)
        );
        app.update(Action::ToggleBlankLines);
        command(&mut app, "align 1 6");
        let ignored = ("right line 6 is ignored by the current options", true);
        assert_eq!(message(&app), ignored);
        command(&mut app, "align");
        app.update(Action::Open);
        app.update(Action::Down(5));
        app.update(Action::Open);
        assert_eq!(message(&app), ignored);
        assert!(app.pick.is_some(), "choose another line");
        assert!(app.session.options.align.is_empty());
        command(&mut app, "noalign");
        assert_eq!(message(&app), ("no lines are pinned", false));
    }

    #[test]
    fn an_empty_side_has_nothing_to_align() {
        let mut app = app("", "a\n");
        app.update(Action::Align);
        assert_eq!(app.pick, None);
        assert_eq!(
            message(&app),
            ("Nothing to align: the left side is empty", true)
        );
        app.update(Action::SwitchPane);
        app.update(Action::Align);
        app.update(Action::Open);
        assert!(message(&app).1, "no left line to choose");
    }

    #[test]
    fn enter_and_scrolling_are_unchanged_when_not_choosing() {
        let mut app = app(&numbered(50), &numbered(50));
        app.update(Action::Open);
        app.update(Action::Down(3));
        assert_eq!((app.top, app.pick), (3, None));
    }
}
