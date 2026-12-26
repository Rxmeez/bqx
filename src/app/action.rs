//! Every command in one table. Key handling, the palette and the help screen
//! all read from it, so they cannot drift apart.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Run,
    ForceRun,
    Cancel,
    Palette,
    Projects,
    FindTable,
    History,
    NewTab,
    CloseTab,
    ReopenTab,
    TabList,
    NextTab,
    PrevTab,
    RenameTab,
    Jobs,
    Help,
    ToggleExplorer,
    FocusExplorer,
    Filters,
    FocusEditor,
    FocusResults,
    CycleFocus,
    Zoom,
    Format,
    ExpandStar,
    Complete,
    Find,
    Replace,
    Comment,
    Save,
    Ask,
    Fix,
    Explain,
    ToggleGhost,
    ToggleVim,
    Theme,
    OpenTableAtCursor,
    Export,
    Refresh,
    LoadAll,
    CopySql,
    CopyMarkdown,
    CopyJson,
    CopyIn,
    CopyTsv,
    Freq,
    Group,
    Describe,
    Profile,
    GotoColumn,
    Plan,
    Quit,
    /// Take the suggested next move.
    Next,
    WebConsole,
    /// Actions for the thing under the cursor.
    Menu,
    Peek,
    /// Every table as a sheet.
    Browse,
    /// Schema next to the query on wide screens.
    Columns,
}

/// Names of the leader groups, for the key guide.
pub const LEADERS: &[(char, &str)] = &[('f', "find"), ('q', "query"), ('d', "data"), ('a', "ask AI"), ('t', "tabs"), ('y', "copy"), ('u', "view")];

pub struct Spec {
    pub action: Action,
    pub name: &'static str,
    pub key: &'static str,
    /// Keys after Space, outside text entry.
    pub leader: &'static str,
    pub group: &'static str,
}

const fn s(action: Action, name: &'static str, key: &'static str, leader: &'static str, group: &'static str) -> Spec {
    Spec { action, name, key, leader, group }
}

use Action as A;
pub const SPECS: &[Spec] = &[
    s(A::Run, "Run statement or selection", "Ctrl+Enter / F5", "r", "Query"),
    s(A::Cancel, "Cancel running query", "Ctrl+X in results", "x", "Query"),
    s(A::Next, "Take the suggested next move", "Ctrl+N", "n", "Query"),
    s(A::WebConsole, "Open in the Google Cloud console", "gx", "o", "Navigate"),
    s(A::Peek, "Peek at the table under the cursor", "K", "k", "Query"),
    s(A::Browse, "Browse all tables: size, age, use", "", "b", "Navigate"),
    s(A::Columns, "Show columns beside the query", "", "us", "View"),
    s(A::Menu, "Actions for the item under the cursor", "right click", "m", "App"),
    s(A::History, "Search query history", "Ctrl+R", "fh", "Query"),
    s(A::Ask, "Ask local AI to write a query", "Ctrl+L", "aa", "Query"),
    s(A::Fix, "Fix query error with local AI", "", "af", "Query"),
    s(A::Explain, "Explain query with local AI", "", "ae", "Query"),
    s(A::Format, "Format SQL", "Alt+F / F8", "qf", "Query"),
    s(A::ExpandStar, "Expand SELECT * into columns", "F9", "qe", "Query"),
    s(A::OpenTableAtCursor, "Open table under cursor", "gd / F4", "qt", "Query"),
    s(A::Save, "Save query with a name", "Ctrl+S", "qs", "Query"),
    s(A::Complete, "Suggest completions", "Ctrl+Space", "", "Query"),
    s(A::Find, "Find in query", "Ctrl+F", "q/", "Query"),
    s(A::Replace, "Replace all in query", "Ctrl+H", "qr", "Query"),
    s(A::Comment, "Toggle comment", "Ctrl+/", "qc", "Query"),
    s(A::CopySql, "Copy whole query", "", "qy", "Query"),
    s(A::Projects, "Switch project", "Ctrl+P", "fp", "Navigate"),
    s(A::FindTable, "Find table", "Ctrl+O", "ft", "Navigate"),
    s(A::Jobs, "Job history", "F3", "j", "Navigate"),
    s(A::TabList, "Switch tab", "Ctrl+G", "fb", "Navigate"),
    s(A::NextTab, "Next tab", "gt / ]", "tl", "Navigate"),
    s(A::PrevTab, "Previous tab", "gT / [", "th", "Navigate"),
    s(A::NewTab, "New query tab", "Ctrl+T", "tn", "Navigate"),
    s(A::CloseTab, "Close tab", ":q / F10", "tc", "Navigate"),
    s(A::ReopenTab, "Reopen closed tab", "Alt+T", "tu", "Navigate"),
    s(A::RenameTab, "Rename tab", "F2", "tr", "Navigate"),
    s(A::CycleFocus, "Next pane", "F6 / Tab", "", "Navigate"),
    s(A::FocusExplorer, "Explore projects, datasets and tables", "Ctrl+E", "e", "Navigate"),
    s(A::FocusEditor, "Focus editor", "", "", "Navigate"),
    s(A::FocusResults, "Focus results", "Ctrl+W j", "", "Navigate"),
    s(A::ToggleExplorer, "Pin the explorer as a sidebar, or unpin it", "Ctrl+B", "ue", "View"),
    s(A::Zoom, "Zoom current pane", "F7 / z", "uz", "View"),
    s(A::Theme, "Change theme", "", "ut", "View"),
    s(A::ToggleVim, "Toggle vim keys", "", "uv", "View"),
    s(A::ToggleGhost, "Toggle AI ghost text", "", "ug", "View"),
    s(A::Refresh, "Refresh metadata", "r", "ur", "View"),
    s(A::Export, "Export results to CSV, Parquet or JSON", "e", "de", "Results"),
    s(A::LoadAll, "Load all rows", "L", "dl", "Results"),
    s(A::Filters, "List filters and remove one", "", "dx", "Results"),
    s(A::Freq, "Frequency table of column", "F", "df", "Results"),
    s(A::Group, "Group by pinned columns", "A", "dg", "Results"),
    s(A::Describe, "Describe all columns", "D", "dd", "Results"),
    s(A::Profile, "Column profile panel", "i", "dp", "Results"),
    s(A::GotoColumn, "Go to column", "c", "dc", "Results"),
    s(A::Plan, "Query plan and job details", "p", "di", "Results"),
    s(A::CopyTsv, "Copy rows as TSV (for Sheets)", "Y", "yt", "Results"),
    s(A::CopyMarkdown, "Copy rows as Markdown", "", "ym", "Results"),
    s(A::CopyJson, "Copy rows as JSON", "", "yj", "Results"),
    s(A::CopyIn, "Copy column as SQL IN (…) list", "", "yi", "Results"),
    s(A::Palette, "Find anything", "Ctrl+K / Ctrl+Shift+P / :", " ", "App"),
    s(A::Help, "Keyboard shortcuts", "F1 / ?", "?", "App"),
    s(A::Quit, "Quit", "Ctrl+Q", "Q", "App"),
];

impl Action {
    /// Words people look for that the name does not contain.
    pub fn also(self) -> &'static str {
        match self {
            A::Export => "download save file excel xlsx",
            A::Freq => "count values distinct histogram unique",
            A::Group => "pivot aggregate sum summarise summarize",
            A::Describe => "statistics stats summary null min max mean",
            A::Profile => "histogram distribution stats",
            A::CopyTsv => "excel spreadsheet clipboard",
            A::FocusExplorer => "sidebar tree browse schema",
            A::ToggleExplorer => "sidebar tree show hide",
            A::WebConsole => "browser ui url link",
            A::History => "past recent previous queries",
            A::Jobs => "history running queries",
            A::Cancel => "stop kill abort",
            A::Format => "prettify beautify indent",
            A::Projects => "change billing account",
            A::Zoom => "fullscreen maximise maximize",
            A::Filters => "clear remove where",
            A::Plan => "execution stages slots explain",
            A::Theme => "colour color dark light",
            A::Refresh => "reload",
            _ => "",
        }
    }
}

/// What the keys of each pane do, for the finder: pane, key, name, synonyms.
pub const PANE_KEYS: &[(&str, char, &str, &str)] = &[
    ("Grid", 's', "Sort ascending", "order"),
    ("Grid", 'S', "Sort descending", "order reverse"),
    ("Grid", 'f', "Filter column…", "where search"),
    ("Grid", '=', "Keep only this value", "filter equals where"),
    ("Grid", '-', "Exclude this value", "filter not where"),
    ("Grid", 'u', "Undo the last step in the grid", "back reset"),
    ("Grid", '/', "Search rows", "find"),
    ("Grid", 'P', "Pin column", "freeze"),
    ("Grid", 'x', "Hide column", "remove drop delete"),
    ("Grid", 'X', "Show all hidden columns", "unhide"),
    ("Grid", '_', "Fit column to its content", "width resize"),
    ("Grid", '>', "Widen column", "width resize"),
    ("Grid", '<', "Shrink column", "width resize narrow"),
    ("Grid", '{', "Move column left", "reorder"),
    ("Grid", '}', "Move column right", "reorder"),
    ("Grid", '(', "Expand STRUCT into columns", "flatten unnest nested record"),
    ("Grid", 'v', "View row vertically", "transpose record detail"),
    ("Grid", 'R', "Repeat the filters and sort over every row", "all full bigquery"),
    ("Grid", 'm', "Select this row", "mark"),
    ("Grid", 'V', "Select a range of rows", "mark visual"),
    ("Grid", 'a', "Select all rows", "mark"),
    ("Grid", 'o', "Open selected rows as a sheet", "subset"),
    ("Grid", 'y', "Copy cell", "yank clipboard"),
    ("Explorer", '/', "Filter the explorer", "search find"),
    ("Explorer", 's', "Query this table", "select"),
    ("Explorer", 'p', "Preview rows for free", "sample head"),
    ("Explorer", 't', "Insert the name into the query", "paste"),
    ("Explorer", 'y', "Copy the name", "yank clipboard"),
    ("Explorer", 'u', "Use this project", "switch"),
    ("Table", 's', "Query this table", "select"),
    ("Table", '2', "Preview rows for free", "sample head data"),
    ("Table", '1', "Show the schema", "columns fields"),
    ("Table", '3', "Show table details", "size partition labels"),
    ("Table", '/', "Filter columns", "search find"),
    ("Table", 'y', "Copy the table name", "yank clipboard"),
    ("Jobs", 'm', "My jobs or everyone's jobs", "project users"),
    ("Jobs", 'f', "Show all, failed or running jobs", "filter errors"),
    ("Jobs", 'x', "Cancel this job", "stop kill"),
    ("Jobs", 'y', "Copy the query of this job", "yank clipboard"),
    ("Jobs", 'i', "Copy the job ID", "yank clipboard"),
];

/// Keys that act on the grid or explorer cursor rather than as commands.
pub const EXTRA_KEYS: &[(&str, &str, &str)] = &[
    ("Vim", "Space", "Every command, one key at a time"),
    ("Vim", "Ctrl+W h j k l", "Move between panes"),
    ("Vim", ":42 :w :q :qa :%s/a/b", "Command line"),
    ("Vim", "U", "Redo (Ctrl+R searches history)"),
    ("Vim", ".", "Repeat the last change"),
    ("Vim", "ciw da( yip >> gcc", "Operators and text objects"),
    ("Editing", "Tab", "Accept suggestion, or indent"),
    ("Editing", "→ at end of line", "Accept ghost text"),
    ("Editing", "Alt+→", "Accept one word of ghost text"),
    ("Editing", "Alt+↑ / Alt+↓", "Move line"),
    ("Editing", "Ctrl+D", "Duplicate line"),
    ("Editing", "Ctrl+Z / Ctrl+Y", "Undo / redo"),
    ("Editing", "Ctrl+C / X / V", "Copy / cut / paste (whole line without a selection)"),
    ("Grid", "h j k l, w b, 0 $", "Move"),
    ("Grid", "gg / G", "First / last row"),
    ("Grid", "Enter", "Inspect cell; in a frequency table, filter by it"),
    ("Grid", "s / S", "Sort ascending / descending (Alt adds a key)"),
    ("Grid", "f", "Filter column: text, >10, !=x, null"),
    ("Grid", "= / -", "Keep / exclude rows with this value"),
    ("Grid", "u", "Remove last filter"),
    ("Grid", "/ n N", "Search, next, previous"),
    ("Grid", "x / X / P", "Hide column / show all / pin"),
    ("Grid", "_ < >", "Fit, shrink, widen column"),
    ("Grid", "{ }", "Move column left / right"),
    ("Grid", "(", "Expand STRUCT into columns"),
    ("Grid", "v", "View row vertically"),
    ("Grid", "R", "Repeat the filters and sort over every row"),
    ("Grid", "V / m / a", "Select a range / one row / all"),
    ("Grid", "o", "Open selected rows as a sheet"),
    ("Grid", "y", "Copy cell"),
    ("Grid", "q", "Back to previous sheet"),
    ("Explorer", "Enter / → / ←", "Open / expand / collapse"),
    ("Explorer", "/", "Filter tables"),
    ("Explorer", "s", "SELECT from table in a new tab"),
    ("Explorer", "t", "Insert table name into the query"),
    ("Explorer", "y", "Copy table name"),
    ("Explorer", "u", "Use this project"),
    ("Jobs", "m", "My jobs / everyone's jobs"),
    ("Jobs", "f", "All / failed / running"),
    ("Jobs", "Enter", "Open query in a new tab"),
    ("Jobs", "x", "Cancel job"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leader_keys_are_unambiguous() {
        for a in SPECS.iter().filter(|a| !a.leader.is_empty()) {
            let clash = SPECS.iter().filter(|b| b.leader.starts_with(a.leader)).count();
            assert_eq!(clash, 1, "Space {} ({})", a.leader, a.name);
            if a.leader.len() > 1 {
                assert!(LEADERS.iter().any(|l| a.leader.starts_with(l.0)), "{}", a.leader);
            }
        }
    }
}
