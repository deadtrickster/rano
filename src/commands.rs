//! Every command, by name, and every key that reaches one: one table of commands
//! and the keymaps, which dispatch, the bar, the help pages, M-x and the cards all read.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::conflict::Take;
use crate::keymap::{Entry, Key, Keymap, Lookup, lookup, seq_emacs, where_is};
use crate::keys::KeyOutcome;

use crate::diffview::{ConflictAct, DiffAct, DiffKind};
use crate::editor::Editor;
use crate::marks::MarkAct;
use crate::picker::PickAct;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    File,
    Edit,
    Mark,
    Search,
    Move,
    Code,
    Buffers,
    Todo,
    View,
    Host,
    Help,
    Diff,
    Conflict,
    List,
    Page,
    Palette,
    Panel,
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::File => "Files",
            Group::Edit => "Editing",
            Group::Mark => "Mark & clipboard",
            Group::Search => "Search & replace",
            Group::Move => "Moving",
            Group::Code => "Code",
            Group::Buffers => "Buffers",
            Group::Todo => "Todo lists",
            Group::View => "View",
            Group::Host => "Host & updates",
            Group::Help => "Help",
            Group::Diff => "Diff view",
            Group::Conflict => "Conflict view",
            Group::List => "Lists",
            Group::Page => "Help pages",
            Group::Palette => "M-x",
            Group::Panel => "Panel",
        }
    }

    pub fn global(self) -> bool {
        !matches!(
            self,
            Group::Diff
                | Group::Conflict
                | Group::List
                | Group::Page
                | Group::Palette
                | Group::Panel
        )
    }
}

pub struct Command {
    pub name: &'static str,
    pub title: &'static str,
    pub group: Group,
    pub doc: &'static str,
    pub run: fn(&mut Editor),
}

const fn cmd(
    name: &'static str,
    title: &'static str,
    group: Group,
    doc: &'static str,
    run: fn(&mut Editor),
) -> Command {
    Command {
        name,
        title,
        group,
        doc,
        run,
    }
}

/// Every command.
pub fn commands() -> &'static [Command] {
    static ALL: OnceLock<Vec<Command>> = OnceLock::new();
    ALL.get_or_init(|| {
        use Group::*;
        vec![
            cmd(
                "set-mode",
                "Mode",
                View,
                "Set this buffer's language; `plain` stops the guessing and `auto` puts \
                 it back.",
                |e| e.start_setmode(),
            ),
            cmd(
                "write-out",
                "Write Out",
                File,
                "Save the buffer, asking for the file name.",
                |e| e.start_write(),
            ),
            // The panel's own keys. Not global commands: without the panel in front of them they
            // have nothing to act on, and the palette should not offer them.
            cmd(
                "panel-send",
                "Send",
                Panel,
                "The panel: send the composer's line, or attach the session under the cursor.",
                |e| e.panel_send(),
            ),
            cmd(
                "panel-send-queued",
                "Queue",
                Panel,
                "The panel: queue the composer's line for after the running turn ends, where the daemon has the lane.",
                |e| e.panel_send_queued(),
            ),
            cmd(
                "panel-new",
                "New Session",
                Panel,
                "The panel: a new session in this folder, and into it.",
                |e| e.panel_new(),
            ),
            cmd(
                "panel-leave",
                "Back to the Text",
                Panel,
                "The panel: give the keyboard back to the text. The conversation stays open.",
                |e| e.panel_leave(),
            ),
            cmd(
                "panel-interrupt",
                "Interrupt",
                Panel,
                "The panel: stop the running turn.",
                |e| e.panel_interrupt(),
            ),
            cmd(
                "panel-up",
                "Up",
                Panel,
                "The panel: the session above, or the conversation a row up.",
                |e| e.panel_up(),
            ),
            cmd(
                "panel-down",
                "Down",
                Panel,
                "The panel: the session below, or the conversation a row down.",
                |e| e.panel_down(),
            ),
            cmd(
                "panel-page-up",
                "Page Up",
                Panel,
                "The panel: a screenful of the conversation up.",
                |e| e.panel_page_up(),
            ),
            cmd(
                "panel-fold-tools",
                "Fold Tools",
                Panel,
                "The panel: collapse a run of tool calls to one line, or open every call.",
                |e| {
                    e.panel.tools_open = !e.panel.tools_open;
                    e.panel.rebuilt();
                },
            ),
            cmd(
                "panel-page-down",
                "Page Down",
                Panel,
                "The panel: a screenful of the conversation down.",
                |e| e.panel_page_down(),
            ),
            cmd(
                "panel-follow",
                "Follow the Folder",
                Panel,
                "The panel: follow the focused file into its own folder, and that folder's \
                 conversation.",
                |e| e.panel_follow(),
            ),
            cmd(
                "diff-copy",
                "Copy from the View",
                Mark,
                "Copy the selected text of a preview to the clipboard.",
                |e| e.copy_view_selection(),
            ),
            cmd(
                "dir",
                "Directory",
                File,
                "Open a folder as a listing: RET enters what is under the cursor, - is the \
                 folder above, r reads it again, q closes it.",
                |e| e.start_dir(),
            ),
            cmd(
                "dir-enter",
                "Enter Entry",
                File,
                "In a folder listing: open the entry under the cursor.",
                |e| e.dir_enter(),
            ),
            cmd(
                "dir-parent",
                "Folder Above",
                File,
                "In a folder listing: the folder above this one.",
                |e| e.dir_parent(),
            ),
            cmd(
                "dir-refresh",
                "Refresh Listing",
                File,
                "In a folder listing: read the folder again.",
                |e| e.dir_refresh(),
            ),
            cmd(
                "insert-file",
                "Read File",
                File,
                "Insert a file's contents at the cursor.",
                |e| e.start_read(),
            ),
            cmd(
                "open-file",
                "Open File",
                File,
                "Open a file (name:line[:col] jumps there).",
                |e| e.start_open(),
            ),
            cmd(
                "make-backup",
                "Make Backup",
                File,
                "Copy the file on disk to a backup name.",
                |e| e.start_backup(),
            ),
            cmd(
                "exit",
                "Exit",
                File,
                "Quit, offering every modified buffer for saving first.",
                |e| e.try_quit(),
            ),
            cmd(
                "newline",
                "Newline",
                Edit,
                "Break the line, keeping its indent.",
                |e| e.newline(),
            ),
            cmd(
                "indent",
                "Indent",
                Edit,
                "Indent the line (or the marked lines).",
                |e| e.indent_line(),
            ),
            cmd(
                "backspace",
                "Backspace",
                Edit,
                "Delete the character before the cursor.",
                |e| e.backspace(),
            ),
            cmd(
                "delete-char",
                "Delete",
                Edit,
                "Delete the character under the cursor.",
                |e| e.delete_at(),
            ),
            cmd(
                "delete-char-cut",
                "Cut Character",
                Edit,
                "Delete the character under the cursor into the cutbuffer.",
                |e| e.delete_char_cut(),
            ),
            cmd("undo", "Undo", Edit, "Undo the last change.", |e| e.undo()),
            cmd("redo", "Redo", Edit, "Redo the last undone change.", |e| {
                e.redo()
            }),
            cmd(
                "justify",
                "Justify",
                Edit,
                "Re-wrap the paragraph to the window width.",
                |e| e.justify(),
            ),
            cmd(
                "sort-lines",
                "Sort",
                Edit,
                "Sort the rows the selection covers whole, or the whole buffer.",
                |e| e.sort_lines(),
            ),
            cmd(
                "execute",
                "Execute",
                Edit,
                "Run a shell command and insert its output.",
                |e| e.start_exec(),
            ),
            cmd(
                "filter",
                "Filter",
                Edit,
                "Filter the marked lines through a shell command.",
                |e| e.start_filter(),
            ),
            cmd(
                "set-mark",
                "Set Mark",
                Mark,
                "Set or clear the mark; the region runs from it to the cursor.",
                |e| e.toggle_mark(),
            ),
            cmd(
                "deactivate-mark",
                "Clear Mark",
                Mark,
                "Clear the mark.",
                |e| e.bs_mut().mark = None,
            ),
            cmd(
                "select-line",
                "Select Line",
                Mark,
                "Mark the row the cursor is on, whole.",
                |e| e.select_line(),
            ),
            cmd(
                "select-all",
                "Select All",
                Mark,
                "Mark the whole buffer.",
                |e| e.select_all(),
            ),
            cmd(
                "cut",
                "Cut",
                Mark,
                "Cut the line, or the marked region.",
                |e| e.cut(),
            ),
            cmd(
                "copy",
                "Copy",
                Mark,
                "Copy the line, or the marked region.",
                |e| e.copy(),
            ),
            cmd(
                "paste",
                "Paste",
                Mark,
                "Paste the cutbuffer at the cursor.",
                |e| e.paste(),
            ),
            cmd(
                "search-forward",
                "Where Is",
                Search,
                "Search forward.",
                |e| e.start_search(),
            ),
            cmd(
                "search-backward",
                "Where Was",
                Search,
                "Search backward.",
                |e| e.start_search_backward(),
            ),
            cmd(
                "next-match",
                "Next",
                Search,
                "Jump to the next match of the last search.",
                |e| e.next_match(),
            ),
            cmd(
                "prev-match",
                "Previous",
                Search,
                "Jump to the previous match of the last search.",
                |e| e.prev_match(),
            ),
            cmd(
                "replace",
                "Replace",
                Search,
                "Search and replace, one pass, asking at each match.",
                |e| e.start_replace(),
            ),
            cmd("forward-char", "Forward", Move, "Move right.", |e| {
                e.move_right()
            }),
            cmd("backward-char", "Back", Move, "Move left.", |e| {
                e.move_left()
            }),
            cmd("next-line", "Next Line", Move, "Move down a line.", |e| {
                e.move_down()
            }),
            cmd("prev-line", "Prev Line", Move, "Move up a line.", |e| {
                e.move_up()
            }),
            cmd(
                "forward-word",
                "Next Word",
                Move,
                "Move to the next word.",
                |e| e.next_word(),
            ),
            cmd(
                "backward-word",
                "Prev Word",
                Move,
                "Move to the previous word.",
                |e| e.prev_word(),
            ),
            cmd(
                "line-start",
                "Home",
                Move,
                "Move to the start of the line (then its first non-blank).",
                |e| e.move_home(),
            ),
            cmd(
                "line-end",
                "End",
                Move,
                "Move to the end of the line.",
                |e| e.move_end(),
            ),
            cmd("page-up", "Prev Page", Move, "Scroll up a page.", |e| {
                e.page_up(e.text_h)
            }),
            cmd("page-down", "Next Page", Move, "Scroll down a page.", |e| {
                e.page_down(e.text_h)
            }),
            cmd(
                "goto-line",
                "Go To Line",
                Move,
                "Go to a line (and column).",
                |e| e.start_goto(),
            ),
            cmd(
                "match-bracket",
                "To Bracket",
                Move,
                "Jump to the bracket matching the one at the cursor, or the innermost one around it.",
                |e| e.match_bracket(),
            ),
            cmd(
                "show-location",
                "Location",
                Move,
                "Say where the cursor is.",
                |e| e.loc_until = Some(Instant::now() + Duration::from_secs(2)),
            ),
            cmd(
                "goto-definition",
                "Definition",
                Code,
                "Jump to the definition of the symbol at the cursor (LSP).",
                |e| e.jump_definition(),
            ),
            cmd(
                "jump-back",
                "Jump Back",
                Code,
                "Return from the last jump.",
                |e| e.jump_back(),
            ),
            cmd(
                "find-usages",
                "Usages",
                Code,
                "List every usage of the symbol at the cursor (LSP).",
                |e| e.find_usages(),
            ),
            cmd(
                "next-diagnostic",
                "Next Diagnostic",
                Code,
                "Jump to the next error or warning.",
                |e| e.jump_next_diag(),
            ),
            cmd(
                "diff-preview",
                // Not "Diff Preview": it previews a markdown file as prose too.
                "Preview",
                Code,
                "Show a diff/patch buffer rendered, a markdown file as prose with its pictures, a PNG as a picture, or a file's merge conflicts side by side.",
                |e| e.toggle_rendered_view(),
            ),
            cmd(
                "reload-preview",
                "Reload",
                View,
                "In a preview: read the file it shows again and draw it fresh — the file may have changed on disk since the preview opened.",
                |e| e.reload_view(),
            ),
            cmd(
                "next-buffer",
                "Next Buffer",
                Buffers,
                "Switch to the next buffer.",
                |e| e.switch_buffer(1),
            ),
            cmd(
                "prev-buffer",
                "Prev Buffer",
                Buffers,
                "Switch to the previous buffer.",
                |e| e.switch_buffer(-1),
            ),
            cmd(
                "buffer-list",
                "Buffer List",
                Buffers,
                "List the open buffers.",
                |e| e.open_buffer_list(),
            ),
            cmd(
                "close-buffer",
                "Close Buffer",
                Buffers,
                "Close this buffer (asks to save a modified one).",
                |e| e.close_buffer(),
            ),
            cmd(
                "todo-tick",
                "Tick",
                Todo,
                "Tick the task on this line; a parent whose children are all done follows.",
                |e| e.todo_toggle(),
            ),
            cmd(
                "todo-section",
                "Tick Section",
                Todo,
                "Give the whole subtree the task's new state.",
                |e| e.todo_cascade(),
            ),
            cmd(
                "todo-decline",
                "Decline",
                Todo,
                "Mark the task declined (the third state).",
                |e| e.todo_decline(),
            ),
            cmd(
                "next-heading",
                "Next Heading",
                Todo,
                "Jump to the next markdown heading.",
                |e| e.todo_next_heading(),
            ),
            cmd(
                "prev-heading",
                "Prev Heading",
                Todo,
                "Jump to the previous markdown heading.",
                |e| e.todo_prev_heading(),
            ),
            cmd(
                "toggle-line-numbers",
                "Line Numbers",
                View,
                "Show or hide the line-number gutter.",
                |e| e.show_line_numbers = !e.show_line_numbers,
            ),
            cmd(
                "toggle-wrap",
                "Wrap",
                View,
                "Turn soft line wrap on or off.",
                |e| e.wrap = !e.wrap,
            ),
            cmd(
                "suspend",
                "Suspend",
                Host,
                "Give the terminal back and stop; `fg` puts the editor back on the screen.",
                |e| e.suspend_wanted = true,
            ),
            cmd(
                "toggle-terminal",
                "Terminal",
                Host,
                "Open the bottom terminal, or give the keyboard back to the text.",
                |e| e.terminal_toggle(),
            ),
            cmd(
                "terminal-focus-text",
                "Text",
                Host,
                "Leave the terminal: the shell keeps running.",
                |e| e.terminal_focus_text(),
            ),
            cmd(
                "terminal-new",
                "New Tab",
                Host,
                "Open a shell in a new bottom-terminal tab.",
                |e| e.terminal_new(),
            ),
            cmd(
                "terminal-close",
                "Close Tab",
                Host,
                "Close the terminal's active tab.",
                |e| e.terminal_close(),
            ),
            cmd(
                "terminal-prev",
                "Prev Tab",
                Host,
                "Switch to the terminal tab on the left.",
                |e| e.bottom.prev(),
            ),
            cmd(
                "terminal-next",
                "Next Tab",
                Host,
                "Switch to the terminal tab on the right.",
                |e| e.bottom.next(),
            ),
            cmd(
                "terminal-grow",
                "Grow",
                Host,
                "Make the terminal strip taller.",
                |e| e.bottom.grow(),
            ),
            cmd(
                "terminal-shrink",
                "Shrink",
                Host,
                "Make the terminal strip shorter.",
                |e| e.bottom.shrink(),
            ),
            cmd(
                "terminal-scroll-up",
                "Scroll Back",
                Host,
                "Scroll the terminal's scrollback back one line.",
                |e| e.terminal_scroll(true),
            ),
            cmd(
                "terminal-scroll-down",
                "Scroll Forward",
                Host,
                "Scroll the terminal's scrollback forward one line.",
                |e| e.terminal_scroll(false),
            ),
            cmd(
                "toggle-panel",
                "Panel",
                Host,
                "Show the conversation panel, or hide it.",
                |e| e.panel_toggle(),
            ),
            cmd(
                "cross-panel",
                "Cross",
                Host,
                "Give the keyboard to the other surface, opening the panel when it is shut.",
                |e| e.panel_cross(),
            ),
            cmd(
                "zoom-panel",
                "Zoom",
                Host,
                "The focused surface takes the whole width, or gives it back.",
                |e| e.panel_zoom(),
            ),
            cmd(
                "send-position",
                "Send Position",
                Host,
                "Send the file, cursor and selection to the host (send_command).",
                |e| e.send_position(),
            ),
            cmd(
                "ask",
                "Ask…",
                Host,
                "Ask about the selection, typing the question: it goes to the host's composer \
                 with the place attached.",
                |e| e.ask_free(),
            ),
            cmd(
                "clear-marks",
                "Clear marks",
                Host,
                "Drop every mark on this buffer.",
                |e| e.ask_clear_marks(),
            ),
            cmd(
                "install-update",
                "Install Update",
                Host,
                "Install the newer release the startup check found.",
                |e| e.update_install(),
            ),
            cmd(
                "plugin-reload",
                "Reload Plugin",
                Host,
                "Read the loaded plugin's `.wasm` again and swap it in only if it compiles and \
                 survives the probe; a failure keeps the one that was working.",
                |e| e.plugin_reload(),
            ),
            cmd(
                "execute-extended-command",
                "Command",
                Help,
                "Run any command by name (M-x).",
                |e| e.open_palette(),
            ),
            cmd(
                "help",
                "Help",
                Help,
                "The help page: how rano works and its keys.",
                |e| e.open_help_overview(),
            ),
            cmd(
                "manual",
                "Manual",
                Help,
                "rano's manual: its own docs as one document, rendered.",
                |e| e.open_manual(),
            ),
            cmd(
                "describe-bindings",
                "All Keys",
                Help,
                "Every key in effect, grouped.",
                |e| e.open_describe_bindings(),
            ),
            cmd(
                "describe-key",
                "Describe Key",
                Help,
                "Press a key to see what it does.",
                |e| e.start_describe_key(),
            ),
            cmd(
                "diff-toggle-split",
                "Split/Unified",
                Diff,
                "Switch between two panels and one.",
                |e| e.diff_act(DiffAct::ToggleSplit),
            ),
            cmd("diff-scroll-up", "Up", Diff, "Scroll up a line.", |e| {
                e.diff_act(DiffAct::Scroll(-1))
            }),
            cmd(
                "diff-scroll-down",
                "Down",
                Diff,
                "Scroll down a line.",
                |e| e.diff_act(DiffAct::Scroll(1)),
            ),
            cmd(
                "diff-page-up",
                "Prev Page",
                Diff,
                "Scroll up a page.",
                |e| e.diff_act(DiffAct::Page(-1)),
            ),
            cmd(
                "diff-page-down",
                "Next Page",
                Diff,
                "Scroll down a page.",
                |e| e.diff_act(DiffAct::Page(1)),
            ),
            cmd("diff-top", "Top", Diff, "Go to the top.", |e| {
                e.diff_act(DiffAct::Top)
            }),
            cmd("diff-bottom", "Bottom", Diff, "Go to the bottom.", |e| {
                e.diff_act(DiffAct::Bottom)
            }),
            cmd(
                "diff-close",
                "Back",
                Diff,
                "Leave the view: back to the text, or to the save question.",
                |e| e.diff_act(DiffAct::Close),
            ),
            cmd(
                "diff-save-anyway",
                "Save Anyway",
                Diff,
                "Overwrite the file on disk with the buffer.",
                |e| e.diff_act(DiffAct::Answer('y')),
            ),
            cmd(
                "diff-dont-save",
                "Don't Save",
                Diff,
                "Leave the file on disk as it is.",
                |e| e.diff_act(DiffAct::Answer('n')),
            ),
            cmd(
                "conflict-next",
                "Next Conflict",
                Conflict,
                "Go to the next conflict.",
                |e| e.diff_act(DiffAct::Conflict(ConflictAct::Move(1))),
            ),
            cmd(
                "conflict-prev",
                "Prev Conflict",
                Conflict,
                "Go to the previous conflict.",
                |e| e.diff_act(DiffAct::Conflict(ConflictAct::Move(-1))),
            ),
            cmd(
                "conflict-compare",
                "Compare",
                Conflict,
                "Cycle ours/theirs, base/ours, base/theirs.",
                |e| e.diff_act(DiffAct::Conflict(ConflictAct::Compare)),
            ),
            cmd(
                "conflict-take-ours",
                "Take Ours",
                Conflict,
                "Resolve this conflict with our side.",
                |e| e.diff_act(DiffAct::Conflict(ConflictAct::Take(Take::Ours))),
            ),
            cmd(
                "conflict-take-theirs",
                "Take Theirs",
                Conflict,
                "Resolve this conflict with their side.",
                |e| e.diff_act(DiffAct::Conflict(ConflictAct::Take(Take::Theirs))),
            ),
            cmd(
                "conflict-take-both",
                "Take Both",
                Conflict,
                "Resolve with both sides, ours first.",
                |e| e.diff_act(DiffAct::Conflict(ConflictAct::Take(Take::OursThenTheirs))),
            ),
            cmd(
                "conflict-take-both-theirs-first",
                "Both, Theirs First",
                Conflict,
                "Resolve with both sides, theirs first.",
                |e| e.diff_act(DiffAct::Conflict(ConflictAct::Take(Take::TheirsThenOurs))),
            ),
            cmd(
                "mark-accept",
                "Accept Hunk",
                Diff,
                "Take the suggestion under the cursor, or keep the edit already on disk.",
                |e| e.mark_act(MarkAct::Accept),
            ),
            cmd(
                "mark-reject",
                "Reject Hunk",
                Diff,
                "Drop the suggestion under the cursor, or put the edited lines back.",
                |e| e.mark_act(MarkAct::Reject),
            ),
            cmd(
                "mark-accept-all",
                "Accept Every Hunk",
                Diff,
                "Take every suggestion and keep every edit this file's marks hold.",
                |e| e.mark_act(MarkAct::AcceptAll),
            ),
            cmd(
                "mark-reject-all",
                "Reject Every Hunk",
                Diff,
                "Drop every suggestion and revert every edit this file's marks hold.",
                |e| e.mark_act(MarkAct::RejectAll),
            ),
            cmd(
                "mark-accept-reply",
                "Accept This Reply's Hunks",
                Edit,
                "Take every suggestion and keep every edit one reply or call set, in every file.",
                |e| e.mark_act(MarkAct::AcceptReply),
            ),
            cmd(
                "mark-reject-reply",
                "Reject This Reply's Hunks",
                Edit,
                "Drop or revert every hunk one reply or call set, in every file.",
                |e| e.mark_act(MarkAct::RejectReply),
            ),
            cmd(
                "mark-accept-every",
                "Accept Every Hunk in Every File",
                Edit,
                "Take every suggestion and keep every edit, in every open file.",
                |e| e.mark_act(MarkAct::AcceptEvery),
            ),
            cmd(
                "mark-reject-every",
                "Reject Every Hunk in Every File",
                Edit,
                "Drop or revert every hunk, in every open file.",
                |e| e.mark_act(MarkAct::RejectEvery),
            ),
            cmd(
                "mark-clear",
                "Clear Marks",
                Edit,
                "Drop every mark in every open file, decided or not.",
                |e| e.clear_marks(None),
            ),
            cmd("list-up", "Up", List, "Select the previous item.", |e| {
                e.picker_act(PickAct::Move(-1))
            }),
            cmd("list-down", "Down", List, "Select the next item.", |e| {
                e.picker_act(PickAct::Move(1))
            }),
            cmd("list-page-up", "Prev Page", List, "Up a page.", |e| {
                e.picker_act(PickAct::Page(-1))
            }),
            cmd("list-page-down", "Next Page", List, "Down a page.", |e| {
                e.picker_act(PickAct::Page(1))
            }),
            cmd("list-top", "First", List, "Select the first item.", |e| {
                e.picker_act(PickAct::Top)
            }),
            cmd("list-bottom", "Last", List, "Select the last item.", |e| {
                e.picker_act(PickAct::Bottom)
            }),
            cmd("list-accept", "Go", List, "Go to the selected item.", |e| {
                e.picker_act(PickAct::Accept)
            }),
            cmd("list-close", "Close", List, "Close the list.", |e| {
                e.picker_act(PickAct::Close)
            }),
            cmd(
                "list-delete",
                "Close Buffer",
                List,
                "Close the selected buffer.",
                |e| e.picker_act(PickAct::Delete),
            ),
            cmd("page-scroll-up", "Up", Page, "Scroll up a line.", |e| {
                e.info_scroll(-1)
            }),
            cmd(
                "page-scroll-down",
                "Down",
                Page,
                "Scroll down a line.",
                |e| e.info_scroll(1),
            ),
            cmd("page-prev", "Prev Page", Page, "Scroll up a page.", |e| {
                e.info_page(-1)
            }),
            cmd("page-next", "Next Page", Page, "Scroll down a page.", |e| {
                e.info_page(1)
            }),
            cmd("page-top", "Top", Page, "Go to the top.", |e| {
                e.info_scroll(isize::MIN / 2)
            }),
            cmd("page-bottom", "Bottom", Page, "Go to the bottom.", |e| {
                e.info_scroll(isize::MAX / 2)
            }),
            cmd("page-close", "Close", Page, "Close the page.", |e| {
                e.info = None
            }),
            cmd(
                "palette-run",
                "Run",
                Palette,
                "Run the selected command.",
                |e| e.palette_run(),
            ),
            cmd(
                "palette-next",
                "Next",
                Palette,
                "Select the next command.",
                |e| e.palette_move(1),
            ),
            cmd(
                "palette-prev",
                "Previous",
                Palette,
                "Select the previous command.",
                |e| e.palette_move(-1),
            ),
            cmd(
                "palette-backspace",
                "Backspace",
                Palette,
                "Delete the last character typed.",
                |e| e.palette_backspace(),
            ),
            cmd(
                "palette-cancel",
                "Cancel",
                Palette,
                "Close without running anything.",
                |e| e.palette = None,
            ),
        ]
    })
}

pub fn command(name: &str) -> Option<&'static Command> {
    commands().iter().find(|c| c.name == name)
}

/// The keymaps: the global layer and one per mode, the mode's replacing it while open.
#[derive(Debug, Clone)]
pub struct Keymaps {
    pub global: Keymap,
    pub diff: Keymap,
    pub save: Keymap,
    pub patch: Keymap,
    /// A markdown buffer rendered as prose: there is no second panel, so the shared
    /// `diff` map's `s` answers with the reason rather than a re-render.
    pub markdown: Keymap,
    /// A picture: one column, and no keys but its own scrolling.
    pub picture: Keymap,
    /// A CSV or JSON file drawn as a table: one column, and the preview's own two keys.
    pub table: Keymap,
    /// The keys that reach past a view, so a preview is not a place with no way out:
    /// F8, M-W, M-x, M-</M->. Not over the save question, which waits for an answer.
    pub view: Keymap,
    pub conflict: Keymap,
    /// A host's review ([`Editor::open_review`]): M-s sends, M-P closes.
    pub review: Keymap,
    /// A folder listing (the dired): its own keys over the global ones.
    pub dir: Keymap,
    pub list: Keymap,
    pub buffers: Keymap,
    pub page: Keymap,
    pub palette: Keymap,
    /// The panel holds the keyboard: the conversation, its composer and its session pick.
    pub panel: Keymap,
    /// The bottom terminal holds the keyboard: its own chords, and everything else is the
    /// shell's (see `Editor::bottom_key`).
    pub terminal: Keymap,
}

/// Prefix maps whose card shows at once: a help key is pressed to be shown something.
pub const SHOW_AT_ONCE: &[&str] = &["help"];

/// How long a prefix key waits before its card shows (emacs's which-key is slower).
pub const CARD_DELAY: Duration = Duration::from_millis(400);

impl Keymaps {
    /// A map by the name a config names it: `[keys.panel]` is [`Keymaps::panel`].
    pub fn by_name_mut(&mut self, name: &str) -> Option<&mut Keymap> {
        Some(match name {
            "global" => &mut self.global,
            "diff" => &mut self.diff,
            "save" => &mut self.save,
            "patch" => &mut self.patch,
            "markdown" => &mut self.markdown,
            "picture" => &mut self.picture,
            "table" => &mut self.table,
            "view" => &mut self.view,
            "conflict" => &mut self.conflict,
            "review" => &mut self.review,
            "dir" => &mut self.dir,
            "list" => &mut self.list,
            "buffers" => &mut self.buffers,
            "page" => &mut self.page,
            "palette" => &mut self.palette,
            "panel" => &mut self.panel,
            "terminal" => &mut self.terminal,
            _ => return None,
        })
    }

    pub fn standard() -> Keymaps {
        let mut g = Keymap::new("global");
        // Help is a prefix, as emacs's C-h: ^G and F1 open its card.
        for h in ["C-g", "<f1>"] {
            g.bind(&format!("{h} ?"), "help")
                .bind(&format!("{h} {h}"), "help")
                .bind(&format!("{h} k"), "describe-key")
                .bind(&format!("{h} b"), "describe-bindings")
                .bind(&format!("{h} m"), "manual")
                .bind(&format!("{h} x"), "execute-extended-command");
            g.name_prefix(h, "help");
        }
        // The keys both programs promise come from one table, so the head cannot advertise a key
        // rano does not bind: `crate::agent::keys::SHARED`. A row here rebinds (or binds) the
        // same command the chain below names, so the two cannot disagree.
        for row in crate::agent::keys::editor_rows() {
            if command(row.action).is_some() {
                g.bind(row.key, row.action);
            }
        }
        g.bind("C-x", "exit")
            .bind("C-o", "write-out")
            .bind("C-r", "insert-file")
            .bind("C-f", "search-forward")
            .bind("C-b", "search-backward")
            .bind("C-\\", "replace")
            .bind("C-k", "cut")
            .bind("C-u", "paste")
            .bind("C-t", "execute")
            .bind("C-z", "suspend")
            .bind("C-j", "justify")
            .bind("C-c", "show-location")
            .bind("C-/", "goto-line")
            .bind("C-a", "set-mark")
            .bind("C-l", "select-line")
            .bind("M-/", "select-all")
            .bind("C-d", "delete-char-cut")
            .bind("C-e", "line-end")
            .bind("C-h", "backspace")
            .bind("C-n", "next-line")
            .bind("C-p", "prev-line")
            .bind("C-<left>", "backward-word")
            .bind("C-<right>", "forward-word")
            .bind("M-x", "execute-extended-command")
            .bind("M-u", "undo")
            .bind("M-e", "redo")
            .bind("M-a", "set-mark")
            .bind("M-6", "copy")
            .bind("M-b", "prev-match")
            .bind("M-f", "next-match")
            .bind("M-]", "match-bracket")
            .bind("M-d", "next-diagnostic")
            .bind("M-.", "goto-definition")
            .bind("M-,", "jump-back")
            .bind("M-?", "find-usages")
            .bind("M-|", "filter")
            .bind("M-p", "diff-preview")
            .bind("M-n", "toggle-line-numbers")
            .bind("M-\\", "toggle-wrap")
            .bind("M-<", "prev-buffer")
            .bind("M->", "next-buffer")
            .bind("M-g", "dir")
            .bind("M-l", "buffer-list")
            .bind("M-w", "close-buffer")
            .bind("M-s", "send-position")
            .bind("M-v", "install-update")
            // Todo lists are a prefix: the first real submode.
            .bind("M-t t", "todo-tick")
            .bind("M-t c", "todo-section")
            .bind("M-t x", "todo-decline")
            .bind("M-t ]", "next-heading")
            .bind("M-t [", "prev-heading")
            .bind("M-}", "next-heading")
            .bind("M-{", "prev-heading")
            .bind("M-<left>", "backward-word")
            .bind("M-<right>", "forward-word")
            .bind("DEL", "backspace")
            .bind("<delete>", "delete-char")
            .bind("RET", "newline")
            .bind("TAB", "indent")
            .bind("ESC", "deactivate-mark")
            .bind("<left>", "backward-char")
            .bind("<right>", "forward-char")
            .bind("<up>", "prev-line")
            .bind("<down>", "next-line")
            .bind("<home>", "line-start")
            .bind("<end>", "line-end")
            .bind("<pgup>", "page-up")
            .bind("<pgdn>", "page-down")
            .bind("<f2>", "write-out")
            .bind("<f3>", "search-forward")
            .bind("<f4>", "replace")
            .bind("<f5>", "insert-file")
            .bind("<f6>", "execute")
            .bind("<f7>", "make-backup")
            .bind("<f8>", "open-file")
            .bind("<f9>", "sort-lines")
            .bind("<f10>", "justify")
            .bind("<f11>", "goto-line")
            // The F row is a bonus, not a requirement: a laptop keyboard, or a terminal that
            // takes the F row for itself, reaches every command without it.
            .bind("M-o", "open-file")
            .bind("M-c", "make-backup")
            .bind("M-r", "sort-lines")
            .bind("M-h", "set-mode");
        g.name_prefix("M-t", "todo");

        let mut diff = Keymap::new("diff");
        diff.bind("M-6", "diff-copy")
            .bind("s", "diff-toggle-split")
            .bind("TAB", "diff-toggle-split")
            .bind("<up>", "diff-scroll-up")
            .bind("C-p", "diff-scroll-up")
            .bind("<down>", "diff-scroll-down")
            .bind("C-n", "diff-scroll-down")
            .bind("<pgup>", "diff-page-up")
            .bind("<pgdn>", "diff-page-down")
            .bind("SPC", "diff-page-down")
            .bind("<home>", "diff-top")
            .bind("<end>", "diff-bottom")
            .bind("ESC", "diff-close")
            .bind("RET", "diff-close")
            .bind("q", "diff-close")
            .bind("C-g", "diff-close")
            .bind("C-c", "diff-close");
        let mut save = Keymap::new("save diff");
        save.bind("y", "diff-save-anyway")
            .bind("Y", "diff-save-anyway")
            .bind("n", "diff-dont-save")
            .bind("N", "diff-dont-save")
            .bind("d", "diff-close");
        let mut patch = Keymap::new("patch");
        patch.bind("M-p", "diff-close");
        let mut markdown = Keymap::new("markdown");
        markdown
            .bind("M-p", "diff-close")
            .bind("C-r", "reload-preview");
        let mut picture = Keymap::new("picture");
        picture
            .bind("M-p", "diff-close")
            .bind("C-r", "reload-preview");
        // The table preview is the markdown one's shape: one column, its own key, and a
        // reread, because a CSV on disk changes under a preview the same way a file does.
        let mut table = Keymap::new("table");
        table
            .bind("M-p", "diff-close")
            .bind("C-r", "reload-preview");
        let mut view = Keymap::new("view");
        view.bind("<f8>", "open-file")
            .bind("M-w", "close-buffer")
            .bind("M-x", "execute-extended-command")
            .bind("M-<", "prev-buffer")
            .bind("M->", "next-buffer")
            .bind("C-r", "reload-preview");
        let mut dir = Keymap::new("folders");
        dir.bind("RET", "dir-enter")
            .bind("-", "dir-parent")
            .bind("r", "dir-refresh")
            .bind("q", "close-buffer")
            .bind("ESC", "close-buffer")
            .bind("C-g", "close-buffer");
        let mut conflict = Keymap::new("conflicts");
        conflict
            .bind("n", "conflict-next")
            .bind("]", "conflict-next")
            .bind("p", "conflict-prev")
            .bind("[", "conflict-prev")
            .bind("o", "conflict-take-ours")
            .bind("t", "conflict-take-theirs")
            .bind("b", "conflict-take-both")
            .bind("B", "conflict-take-both-theirs-first")
            .bind("c", "conflict-compare")
            .bind("M-p", "diff-close");
        let mut review = Keymap::new("review");
        review
            .bind("M-s", "send-position")
            // A hunk decided where it is read: the letters the conflicts map uses.
            .bind("a", "mark-accept")
            .bind("r", "mark-reject")
            .bind("A", "mark-accept-all")
            .bind("R", "mark-reject-all")
            // The wider nets, and the way out: one reply at a time (yes/no), every reply
            // at once, and the marks cleared.
            .bind("y", "mark-accept-reply")
            .bind("n", "mark-reject-reply")
            .bind("e", "mark-accept-every")
            .bind("E", "mark-reject-every")
            .bind("c", "mark-clear")
            .bind("M-p", "diff-close");

        let mut list = Keymap::new("list");
        list.bind("RET", "list-accept")
            .bind("<up>", "list-up")
            .bind("C-p", "list-up")
            .bind("<down>", "list-down")
            .bind("C-n", "list-down")
            .bind("<pgup>", "list-page-up")
            .bind("<pgdn>", "list-page-down")
            .bind("<home>", "list-top")
            .bind("<end>", "list-bottom")
            .bind("ESC", "list-close")
            .bind("C-g", "list-close")
            .bind("C-c", "list-close")
            .bind("C-x", "list-close")
            .bind("M-l", "list-close")
            .bind("M-?", "list-close");
        let mut buffers = Keymap::new("buffers");
        buffers.bind("<delete>", "list-delete");

        let mut page = Keymap::new("help page");
        page.bind("q", "page-close")
            .bind("ESC", "page-close")
            .bind("RET", "page-close")
            .bind("C-g", "page-close")
            .bind("<up>", "page-scroll-up")
            .bind("C-p", "page-scroll-up")
            .bind("<down>", "page-scroll-down")
            .bind("C-n", "page-scroll-down")
            .bind("<pgup>", "page-prev")
            .bind("<pgdn>", "page-next")
            .bind("SPC", "page-next")
            .bind("<home>", "page-top")
            .bind("<end>", "page-bottom");

        let mut palette = Keymap::new("M-x");
        palette
            .bind("RET", "palette-run")
            .bind("TAB", "palette-run")
            .bind("<down>", "palette-next")
            .bind("C-n", "palette-next")
            .bind("<up>", "palette-prev")
            .bind("C-p", "palette-prev")
            .bind("DEL", "palette-backspace")
            .bind("C-h", "palette-backspace")
            .bind("ESC", "palette-cancel")
            .bind("C-g", "palette-cancel")
            .bind("M-x", "palette-cancel");

        let mut panel = Keymap::new("panel");
        panel
            .bind("RET", "panel-send")
            .bind("TAB", "panel-send-queued")
            .bind("M-n", "panel-new")
            .bind("<up>", "panel-up")
            .bind("C-p", "panel-up")
            .bind("<down>", "panel-down")
            .bind("C-n", "panel-down")
            .bind("<pgup>", "panel-page-up")
            .bind("<pgdn>", "panel-page-down")
            .bind("ESC", "panel-leave")
            .bind("C-c", "panel-interrupt")
            .bind("M-f", "panel-follow")
            .bind("M-t", "panel-fold-tools");

        let mut terminal = Keymap::new("terminal");
        terminal
            .bind("M-0", "terminal-focus-text")
            .bind("M-n", "terminal-new")
            .bind("M-w", "terminal-close")
            .bind("M-[", "terminal-prev")
            .bind("M-]", "terminal-next")
            .bind("M-+", "terminal-grow")
            .bind("M--", "terminal-shrink")
            .bind("<pgup>", "terminal-scroll-up")
            .bind("<pgdn>", "terminal-scroll-down");

        let mut k = Keymaps {
            global: g,
            diff,
            save,
            patch,
            markdown,
            picture,
            table,
            view,
            conflict,
            review,
            dir,
            list,
            buffers,
            page,
            palette,
            panel,
            terminal,
        };
        // The compiled-in presets, so `Keymaps::standard()` alone has a working M-k;
        // `Editor::new` binds the host's config over them.
        k.bind_ask(&crate::ask::default_presets());
        k
    }

    /// `M-k` from the presets: a key each, then ask… and clear marks. The map is
    /// replaced whole, so a key a newer config dropped does not linger.
    pub fn bind_ask(&mut self, presets: &[crate::ask::AskPreset]) {
        let mut ask = Keymap::new("ask");
        for p in presets {
            ask.bind(&p.key.emacs(), &format!("{}{}", crate::ask::BIND, p.id));
        }
        ask.bind("k", "ask").bind("c", "clear-marks");
        self.global.set_prefix("M-k", ask);
    }
}

/// The global bar, in nano's order: the commands worth a slot, as many as fit; `@KEY`
/// is a prefix, shown as its key and its map's name.
pub const BAR: &[&str] = &[
    "@C-g",
    "exit",
    "write-out",
    "insert-file",
    "search-forward",
    "replace",
    "cut",
    "paste",
    "execute",
    "justify",
    "show-location",
    "goto-line",
    "undo",
    "redo",
    "set-mark",
    "copy",
    "execute-extended-command",
    "match-bracket",
    "search-backward",
    "prev-match",
    "next-match",
    "backward-word",
    "forward-word",
    "next-diagnostic",
    "goto-definition",
    "jump-back",
    "find-usages",
    "toggle-line-numbers",
    "toggle-wrap",
    "filter",
    "prev-buffer",
    "next-buffer",
    "buffer-list",
    "close-buffer",
    "diff-preview",
    "@M-k",
    "send-position",
];

/// A key sequence that has started but not finished: a prefix or `describe-key`.
#[derive(Debug, Default)]
pub struct Pending {
    pub keys: Vec<Key>,
    pub since: Option<Instant>,
    /// `describe-key`: the next whole sequence is described, not run.
    pub describe: bool,
    /// The loop drew this prefix's card already, so it redraws once when the delay passes.
    pub card_shown: bool,
}

/// What the dispatcher decided, owned so the keymaps are not borrowed while a
/// command runs.
enum Decision {
    Run(String),
    Prefix,
    Unbound,
}

impl Editor {
    /// The keymaps in effect, most specific first: a host's maps (last pushed first)
    /// over the editor's own, so a host's chord works in a list or a diff too.
    pub(crate) fn active_keymaps(&self) -> Vec<&Keymap> {
        let mut stack: Vec<&Keymap> = self.host_keymaps.iter().rev().collect();
        stack.extend(self.editor_keymaps());
        stack
    }

    /// The editor's own maps, without a host's: what decides whether an unbound
    /// character is typed, which a host map on top must not change.
    pub(crate) fn editor_keymaps(&self) -> Vec<&Keymap> {
        let k = &self.keymaps;
        if self.focus == crate::editor::Focus::Terminal && self.bottom.open {
            // The terminal's own chords, over the global layer: what help, M-x and the bars read.
            return vec![&k.terminal, &k.global];
        }
        if self.palette.is_some() {
            return vec![&k.palette];
        }
        if self.info.is_some() {
            return vec![&k.page];
        }
        if let Some(kind) = self.diff_kind() {
            let own = match kind {
                DiffKind::Save => &k.save,
                DiffKind::Patch => &k.patch,
                DiffKind::Markdown => &k.markdown,
                DiffKind::Picture => &k.picture,
                DiffKind::Table => &k.table,
                DiffKind::Conflict => &k.conflict,
                DiffKind::Review => &k.review,
            };
            // The keys that reach past a view sit under the view's own, except the save
            // question; the global layer is last, so the editor's keys still reach.
            return match kind {
                DiffKind::Save => vec![own, &k.diff, &k.global],
                _ => vec![own, &k.diff, &k.view, &k.global],
            };
        }
        if self.picker.is_some() {
            return if self.picker_is_buffers() {
                vec![&k.buffers, &k.list]
            } else {
                vec![&k.list]
            };
        }
        // A folder listing: its own keys over the global ones, so movement and search
        // work while it is open.
        if self.bs().dir.is_some() {
            return vec![&k.dir, &k.global];
        }
        // The panel holds the keyboard: its own map over the global one, which is what makes the
        // bar and the help pages name the panel's keys the way they name every mode's.
        if self.focus == crate::editor::Focus::Panel {
            return vec![&k.panel, &k.global];
        }
        vec![&k.global]
    }

    /// One key through the keymaps: a command runs, a prefix waits, and an unbound
    /// printable character is typed. A name no command has came from a host's map.
    pub(crate) fn dispatch_key(&mut self, key: Key) -> KeyOutcome {
        let mut seq = std::mem::take(&mut self.pending.keys);
        let describing = std::mem::take(&mut self.pending.describe);
        self.pending.since = None;
        seq.push(key);
        let decision = match lookup(&self.active_keymaps(), &seq) {
            Lookup::Command(c) => Decision::Run(c.to_string()),
            Lookup::Prefix(_) => Decision::Prefix,
            Lookup::Unbound => Decision::Unbound,
        };
        match decision {
            Decision::Prefix => {
                self.pending.keys = seq;
                self.pending.since = Some(Instant::now());
                self.pending.describe = describing;
            }
            Decision::Run(name) if describing => self.show_description(&seq, Some(&name)),
            // A preset's key binds `ask:<id>`: presets are config, not table commands, so the
            // dispatcher runs them before an unknown name is handed to the host.
            Decision::Run(name) if crate::ask::preset_of(&name).is_some() => {
                let id = crate::ask::preset_of(&name).unwrap_or_default().to_owned();
                self.ask(&id)
            }
            Decision::Run(name) if command(&name).is_none() => return KeyOutcome::Host(name),
            // Esc with a command in flight stops it first, ahead of everything else Esc
            // backs out of: a process the editor still holds is the more urgent thing to
            // cancel, and stopping it leaves the buffer exactly as it was.
            Decision::Run(name) if name == "deactivate-mark" && self.stop_running_command() => {}
            // Esc over a lookup the server has not answered backs out of it too: the
            // operator has decided they do not want the jump, and an answer arriving
            // afterwards must not make one anyway.
            Decision::Run(name) if name == "deactivate-mark" && self.cancel_definition_lookup() => {
            }
            // The editor hands back a key it has no use for (`keys.rs:8-21`). With no mark, no view
            // and no prompt there is nothing of the editor's to cancel, so Esc belongs to the host:
            // the embedded pane moves focus, and standalone rano ignores `Unhandled`, which is why
            // its own behaviour does not change.
            Decision::Run(name) if name == "deactivate-mark" && !self.something_to_cancel() => {
                return KeyOutcome::Unhandled;
            }
            Decision::Run(name) => self.run_command(&name),
            Decision::Unbound if describing => self.show_description(&seq, None),
            Decision::Unbound => {
                if seq.len() == 1
                    && let Some(c) = key.printable()
                {
                    if self.palette.is_some() {
                        self.palette_type(c);
                    } else if self
                        .editor_keymaps()
                        .first()
                        .is_some_and(|m| m.name == "global")
                    {
                        self.insert_char(c);
                    } else {
                        // A mode (a list, a diff, help) types nothing.
                        return KeyOutcome::Unhandled;
                    }
                } else if seq.len() > 1 {
                    // C-g and ESC are how a prefix is abandoned, as in emacs.
                    if key == Key::ctrl('g') || key == Key::plain(crate::term::KeyCode::Esc) {
                        self.flash("Quit");
                    } else {
                        self.flash(&format!("{} is undefined", seq_emacs(&seq)));
                    }
                } else {
                    return KeyOutcome::Unhandled;
                }
            }
        }
        KeyOutcome::Handled
    }

    /// Whether Esc has something of the editor's own to back out of — a mark, a view, a prompt.
    /// What is not here belongs to the host: see the `deactivate-mark` arm in the dispatcher.
    /// A running command is the exception, and is stopped before this is ever asked.
    pub(crate) fn something_to_cancel(&self) -> bool {
        self.bs().mark.is_some()
            || self.info.is_some()
            || self.palette.is_some()
            || self.diff_view.is_some()
            || self.prompt.is_some()
    }

    /// Run a command by name, and remember it for `M-x`'s ordering.
    /// The strip's keyboard, and its open/hidden/shut. `M-0` is one command through all three:
    /// **hidden** when the strip holds the keyboard (the shells keep running - hiding is hiding),
    /// **shown** when it is hidden, **opened** when it was never open. Closing - stopping the
    /// processes - is `M-w`'s own thing, and the two are never confused.
    pub(crate) fn terminal_toggle(&mut self) {
        if self.bottom.hidden {
            self.bottom.hidden = false;
            self.focus = crate::editor::Focus::Terminal;
            return;
        }
        match (self.bottom.open, self.focus) {
            // Focused: HIDE the strip. The shells keep running in their tabs; the text has the
            // frame back, and M-0 brings the strip - and the shells - right back.
            (true, crate::editor::Focus::Terminal) => {
                self.bottom.hidden = true;
                self.focus = crate::editor::Focus::Text;
            }
            // Open and not focused (a click in the text, Esc): the keyboard comes back to it.
            (true, _) => self.focus = crate::editor::Focus::Terminal,
            // Shut: open a shell, and the keyboard goes with it.
            (false, _) => {
                let cwd = std::env::current_dir().unwrap_or_default();
                let _ = self.bottom.toggle(
                    &cwd,
                    self.text_w as u16,
                    12,
                    self.config.terminal_scrollback,
                );
                self.focus = crate::editor::Focus::Terminal;
            }
        }
    }

    pub(crate) fn terminal_focus_text(&mut self) {
        self.focus = crate::editor::Focus::Text;
    }

    pub(crate) fn terminal_new(&mut self) {
        let cwd = std::env::current_dir().unwrap_or_default();
        let _ = self.bottom.new_tab(
            &cwd,
            self.text_w as u16,
            12,
            self.config.terminal_scrollback,
        );
    }

    pub(crate) fn terminal_close(&mut self) {
        self.bottom.close_active();
        if !self.bottom.open {
            self.focus = crate::editor::Focus::Text;
        }
    }

    pub(crate) fn terminal_scroll(&mut self, up: bool) {
        if let Some(t) = self.bottom.tabs.get_mut(self.bottom.active) {
            if up {
                t.scroll_up(1);
            } else {
                t.scroll_down(1);
            }
        }
    }

    /// The operator's `[keys]` lines, applied once after the maps are built: a binding, an
    /// unbinding, or a refusal that names the line rather than being silently dropped. A line
    /// never takes the editor down — everything `Keymap::bind` would panic on is refused here.
    pub(crate) fn apply_key_config(&mut self) {
        let bindings = self.config.key_bindings.clone();
        let mut problems = std::mem::take(&mut self.config.key_problems);
        // The host's keys are compared as parsed sequences, not spellings: `S-M-i` is the
        // host's `M-i` written another way, and it is no less a takeover.
        let host: Vec<Vec<crate::keymap::Key>> = crate::agent::keys::SHARED
            .iter()
            .filter(|s| s.scope == crate::agent::keys::Scope::Host)
            .filter_map(|s| crate::keymap::parse_seq(s.key))
            .collect();
        for b in bindings {
            let Some(seq) = crate::keymap::parse_seq(&b.chord) else {
                problems.push(format!(
                    "config.toml:{}: {:?} is not a chord",
                    b.line, b.chord
                ));
                continue;
            };
            if seq.is_empty() {
                problems.push(format!("config.toml:{}: an empty chord", b.line));
                continue;
            }
            if host.contains(&seq) {
                problems.push(format!(
                    "config.toml:{}: {} belongs to the host, not to a map",
                    b.line, b.chord
                ));
                continue;
            }
            let Some(map) = self.keymaps.by_name_mut(&b.map) else {
                problems.push(format!("config.toml:{}: no map {:?}", b.line, b.map));
                continue;
            };
            // A chord whose prefix is a bound command is a typo, not a binding: `C-x k` goes
            // through Quit. `Keymap::bind` panics on it, so it is refused before it runs.
            let map_ref: &Keymap = &*map;
            let through =
                (1..seq.len()).find_map(|i| match crate::keymap::lookup(&[map_ref], &seq[..i]) {
                    crate::keymap::Lookup::Command(_) => Some(
                        seq[..i]
                            .iter()
                            .map(|k| k.emacs())
                            .collect::<Vec<_>>()
                            .join(" "),
                    ),
                    _ => None,
                });
            if let Some(prefix) = through {
                problems.push(format!(
                    "config.toml:{}: {} goes through {}, which is a command",
                    b.line, b.chord, prefix
                ));
                continue;
            }
            if b.command.is_empty() {
                map.unbind(&b.chord);
                continue;
            }
            if command(&b.command).is_none() {
                problems.push(format!(
                    "config.toml:{}: no command {:?}",
                    b.line, b.command
                ));
                continue;
            }
            map.bind(&b.chord, &b.command);
        }
        self.config.key_problems = problems;
    }

    pub(crate) fn run_command(&mut self, name: &str) {
        let Some(c) = command(name) else {
            self.flash(&format!("No command {name}"));
            return;
        };
        // M-x itself is how commands are reached, not one to be offered.
        if c.group.global() && c.name != "execute-extended-command" {
            self.command_history.retain(|n| *n != c.name);
            self.command_history.insert(0, c.name);
        }
        (c.run)(self);
    }

    /// The prefix card to show now, if any: after [`CARD_DELAY`], or at once for help.
    pub(crate) fn pending_card(&self) -> Option<(&Keymap, Vec<Key>)> {
        let since = self.pending.since?;
        match lookup(&self.active_keymaps(), &self.pending.keys) {
            Lookup::Prefix(m)
                if SHOW_AT_ONCE.contains(&m.name.as_str()) || since.elapsed() >= CARD_DELAY =>
            {
                Some((m, self.pending.keys.clone()))
            }
            _ => None,
        }
    }

    /// Whether a prefix is waiting for its card's delay, so the loop comes back to draw
    /// it.
    pub(crate) fn card_due(&self) -> Option<Duration> {
        let since = self.pending.since?;
        CARD_DELAY.checked_sub(since.elapsed())
    }

    /// The bar's entries for what is in effect, `(key, title)` in the configured
    /// notation: a pending prefix, the global layer's [`BAR`], or a mode's maps.
    pub(crate) fn bar_items(&self) -> Vec<(String, String)> {
        let nano = self.config.notation;
        let note = |seq: &[Key]| crate::help::notation(nano, seq);
        let stack = self.active_keymaps();
        if !self.pending.keys.is_empty()
            && let Lookup::Prefix(m) = lookup(&stack, &self.pending.keys)
        {
            return entries_of(m, self);
        }
        if self.focus == crate::editor::Focus::Terminal && self.bottom.open {
            // The terminal answers its own chords and everything else is the shell's: the bar
            // says what the focused surface answers, not what the layers underneath it would.
            let term = &self.keymaps.terminal;
            let mut out = Vec::new();
            for (k, e) in term.entries() {
                if let Entry::Command(c) = e
                    && let Some(cmd) = command(c)
                {
                    out.push((note(std::slice::from_ref(k)), cmd.title.to_string()));
                }
            }
            // The host's surface keys apply wherever the keyboard is: the panel and the crossing
            // are reachable from the shell too.
            let host: Vec<&crate::keymap::Keymap> = self.host_keymaps.iter().rev().collect();
            for m in host {
                for (k, e) in m.entries() {
                    if let Entry::Command(c) = e
                        // The terminal's own map may already carry this host key to the same
                        // command; the bar need not say it twice.
                        && crate::keymap::lookup(&[term], std::slice::from_ref(k))
                            != crate::keymap::Lookup::Command(c.as_str())
                        && let Some(cmd) = command(c)
                    {
                        out.push((note(std::slice::from_ref(k)), cmd.title.to_string()));
                    }
                }
            }
            return out;
        }
        if self
            .editor_keymaps()
            .first()
            .is_some_and(|m| m.name == "global")
        {
            return BAR
                .iter()
                .filter_map(|name| {
                    if let Some(prefix) = name.strip_prefix('@') {
                        let seq = crate::keymap::parse_seq(prefix)?;
                        let Lookup::Prefix(m) = lookup(&stack, &seq) else {
                            return None;
                        };
                        return Some((note(&seq), prefix_title(m)));
                    }
                    let seq = where_is(&stack, name).into_iter().next()?;
                    Some((note(&seq), command(name)?.title.to_string()))
                })
                .collect();
        }
        let mut out: Vec<(String, String)> = Vec::new();
        let mut seen: Vec<&str> = Vec::new();
        for m in &stack {
            for (k, e) in m.entries() {
                if let Entry::Command(c) = e
                    && !seen.contains(&c.as_str())
                    && lookup(&stack, &[*k]) == Lookup::Command(c)
                {
                    seen.push(c);
                    if let Some(cmd) = command(c) {
                        out.push((note(std::slice::from_ref(k)), cmd.title.to_string()));
                    }
                }
            }
        }
        out
    }
}

/// A prefix as an entry's title: its map's name, capitalised, then `…`.
pub(crate) fn prefix_title(m: &Keymap) -> String {
    let mut c = m.name.chars();
    let first: String = c
        .next()
        .map(|f| f.to_uppercase().collect())
        .unwrap_or_default();
    format!("{first}{}…", c.as_str())
}

/// A map's entries as `(key, title)`, one per command (its first key). The title of
/// an `ask:<id>` entry is its preset's label, which only the editor can find.
pub(crate) fn entries_of(m: &Keymap, ed: &Editor) -> Vec<(String, String)> {
    let nano = ed.config.notation;
    let key = |k: &Key| crate::help::notation(nano, std::slice::from_ref(k));
    let mut out = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for (k, e) in m.entries() {
        match e {
            Entry::Command(c) if !seen.contains(&c.as_str()) => {
                seen.push(c);
                if let Some(title) = ed.entry_title(c) {
                    out.push((key(k), title));
                }
            }
            Entry::Prefix(p) => out.push((key(k), prefix_title(p))),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_maps(k: &Keymaps) -> Vec<&Keymap> {
        vec![
            &k.global,
            &k.diff,
            &k.save,
            &k.patch,
            &k.markdown,
            &k.picture,
            &k.view,
            &k.conflict,
            &k.review,
            &k.dir,
            &k.list,
            &k.buffers,
            &k.page,
            &k.palette,
            &k.panel,
            &k.terminal,
        ]
    }

    #[test]
    fn every_bound_command_exists_and_every_name_is_unique() {
        let mut names: Vec<&str> = commands().iter().map(|c| c.name).collect();
        let n = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), n, "a command name is used twice");
        let k = Keymaps::standard();
        for m in all_maps(&k) {
            for (seq, c) in m.flatten() {
                // A preset's key binds `ask:<id>`, which is config rather than a table
                // command; the dispatcher runs one itself.
                assert!(
                    command(&c).is_some() || crate::ask::preset_of(&c).is_some(),
                    "{} in {} names no command {c}",
                    seq_emacs(&seq),
                    m.name
                );
            }
        }
    }

    /// The nano keymap carries every command the maps know: nothing in the command table is
    /// reachable only through a function key — a laptop keyboard, or a terminal that takes the
    /// F row for itself, can still do everything.
    #[test]
    fn every_command_has_a_chord_a_laptop_can_type() {
        let k = Keymaps::standard();
        // The host's own chords — M-i, C-], M-m, M-0 — live in the host map the binary
        // pushes, not in these sixteen; they are laptop chords by design, so the host's
        // commands are covered by construction and exempt here.
        let mut covered: Vec<(&'static str, bool)> = commands()
            .iter()
            .filter(|c| c.group != Group::Host)
            .map(|c| (c.name, false))
            .collect();
        for m in all_maps(&k) {
            for (seq, c) in m.flatten() {
                let laptop = !seq
                    .iter()
                    .any(|key| matches!(key.code, crate::term::KeyCode::F(_)));
                if laptop
                    && let Some(e) = command(&c)
                    && let Some(slot) = covered.iter_mut().find(|(n, _)| *n == e.name)
                {
                    slot.1 = true;
                }
            }
        }
        let holes: Vec<&'static str> = covered
            .iter()
            .filter(|(_, ok)| !*ok)
            .map(|(n, _)| *n)
            .collect();
        assert!(
            holes.is_empty(),
            "commands only on function keys, or bound nowhere: {holes:?}"
        );
    }

    /// Every `ask:<id>` the standard map binds names a compiled-in preset, and the two
    /// fixed keys are there: a typo would otherwise be a key that flashes and does nothing.
    #[test]
    fn the_ask_prefix_binds_the_presets_and_its_two_fixed_keys() {
        let k = Keymaps::standard();
        let ask = match lookup(&[&k.global], &crate::keymap::parse_seq("M-k").unwrap()) {
            Lookup::Prefix(m) => m,
            other => panic!("M-k is not a prefix: {other:?}"),
        };
        let defaults = crate::ask::default_presets();
        let mut seen: usize = 0;
        for (_, name) in ask.flatten() {
            match crate::ask::preset_of(&name) {
                Some(id) => {
                    assert!(
                        defaults.iter().any(|p| p.id == id),
                        "{id} is no compiled-in preset"
                    );
                    seen += 1;
                }
                None => assert!(
                    command(&name).is_some(),
                    "{name} is neither a command nor a preset"
                ),
            }
        }
        assert_eq!(seen, defaults.len(), "every preset has a key");
        let fixed = ask.flatten();
        assert!(fixed.iter().any(|(_, n)| n == "ask"), "no free-text key");
        assert!(
            fixed.iter().any(|(_, n)| n == "clear-marks"),
            "no clear-marks key"
        );
    }

    /// Every global command is reachable by a key or by `M-x`, and the bar's
    /// entries all have a key.
    #[test]
    fn the_bar_names_bound_global_commands() {
        let k = Keymaps::standard();
        for name in BAR {
            if let Some(p) = name.strip_prefix('@') {
                let seq = crate::keymap::parse_seq(p).unwrap();
                assert!(
                    matches!(lookup(&[&k.global], &seq), Lookup::Prefix(_)),
                    "{p}"
                );
                continue;
            }
            let c = command(name).unwrap_or_else(|| panic!("{name}"));
            assert!(c.group.global(), "{name}");
            assert!(
                !where_is(&[&k.global], name).is_empty(),
                "{name} has no key"
            );
        }
    }

    #[test]
    fn every_mode_command_has_a_key_in_its_mode() {
        let k = Keymaps::standard();
        let maps = all_maps(&k);
        for c in commands().iter().filter(|c| !c.group.global()) {
            assert!(
                maps.iter()
                    .any(|m| m.flatten().iter().any(|(_, n)| n == c.name)),
                "{} is bound nowhere",
                c.name
            );
        }
    }
}
