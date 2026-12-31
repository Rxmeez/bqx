//! Every command in one table. Key handling, the palette and the help screen
//! all read from it, so they cannot drift apart.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Run,
    RunCte,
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
    Config,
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
    CopyAs,
    FacetFilter,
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
    /// This result against the one before; in a comparison, the other side.
    Compare,
    CompareWith,
    /// Draws the grid as a chart.
    Chart,
    /// Ideas that lower the cost, each tried with a dry run.
    Cheaper,
    /// Two queries of any size, joined on their dimensions.
    Versus,
    /// Actions for the thing under the cursor.
    Menu,
    Peek,
    /// Every table as a sheet.
    Browse,
    /// Schema next to the query on wide screens.
    Columns,
    /// Materialize results or slice into a BigQuery destination table.
    SaveTable,
    /// Browse child statements of a multi-statement BigQuery script.
    ScriptJobs,
    /// Open saved `.sql` files from the configured queries folder.
    SavedFiles,
    /// Save the current query to a `.sql` file in `queries_dir`.
    SaveFile,
    /// Edit the current query in `$EDITOR`.
    ExternalEditor,
    /// Confirm sending SQL/schemas to a non-local AI endpoint.
    ConfirmRemoteAi,
    /// Go on with another AI provider, as the limit of this one is reached.
    SwitchAi,
    /// Open or create a disposable mini-dashboard.
    Dashboards,
    /// Switch, create, rename, or delete named workspaces (tab groups).
    Workspaces,
    /// Pin the active query/result/chart to a mini-dashboard via Widget Studio.
    PinToDashboard,
    /// Confirmed refresh of dashboard widgets above the cost limit.
    ForceDashRefresh,
    /// Launch the interactive walkthrough tutorial.
    Tutorial,
    /// Open the 3-step First-Time Setup Wizard (BigQuery, AI provider, theme & keys).
    SetupWizard,
    /// Open the AI Provider Switcher (Ollama, Claude CLI, Codex CLI, Gemini CLI, APIs).
    AiProvider,
    AiData,
    AiStepBack,
    ConfirmAiData,
    /// Lists the notes about tables and terms.
    Notes,
    /// Saves the note the AI proposes.
    KeepNote,
    /// Create a mini-dashboard with AI (Blueprint Preview -> dry-run verified widgets).
    AiDashboard,
    /// Inject a default partition filter into the current SELECT query.
    AddPartitionFilter,
    /// Open the @parameter form for the current query tab.
    EditParams,
    /// Toggle terminal mouse capture (App mouse mode vs native Select text mode).
    ToggleMouse,
    /// Copy the active dashboard's KPIs, charts, and tables as Markdown.
    DashCopyMarkdown,
    /// Ask AI to optimize slow/skewed/spilled stages from the query execution plan.
    OptimizePlan,
    /// Open the full AI thinking/reasoning trace in a scrollable drawer.
    ShowThought,
    /// Run current query alongside another tab/query in parallel and diff rows, cost & latency.
    VerifyRefactor,
    /// Confirmed launch of VerifyRefactor when combined cost exceeds threshold.
    ForceVerifyRefactor,
    /// Diff two BigQuery table schemas & nested STRUCT fields ($0 metadata).
    SchemaDiff,
    /// Toggle inline numeric heatmap shading and header distribution sparklines in Results.
    ToggleHeatmap,
    /// Compile active Results filters, sorts, and hidden columns into clean BigQuery SQL.
    RecipeSql,
    /// Open the BigQuery Savings Vault & 12-week query activity heatmap.
    SavingsVault,
    /// Confirmed quit when unsaved files, active exports, or running queries exist.
    ForceQuit,
    /// Confirmed removal of the selected dashboard widget (`d`).
    ConfirmDeleteWidget,
    /// Confirmed clearing of a non-empty multi-turn AI conversation.
    ConfirmClearAiChat,
}

/// Names of the leader groups, for the key guide, in its order.
pub const LEADERS: &[(char, &str)] = &[('f', "find"), ('q', "query"), ('d', "data"), ('c', "compare"), ('a', "AI"), ('D', "dashboards"), ('t', "tabs"), ('u', "view")];

/// Leader keys of before 0.46 and what replaced them, for fingers that still
/// know the old ones.
pub const MOVED: &[(&str, &str)] = &[
    ("v", "cv"), ("dv", "cc"), ("dV", "cr"), ("dj", "cq"), ("td", "cs"), ("dP", "Dp"), ("dM", "Dy"), ("ad", "Da"), ("W", "tw"), ("dh", "uh"),
];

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
    s(A::Cancel, "Cancel running query or draft", "Ctrl+X in results", "x", "Query"),
    s(A::Next, "Take the suggested next move", "Ctrl+N", "n", "Query"),
    s(A::WebConsole, "Open in the Google Cloud console", "gx", "o", "Navigate"),
    s(A::Peek, "Peek at the table under the cursor", "K", "k", "Query"),
    s(A::Browse, "Browse all tables: size, age, use", "", "b", "Navigate"),
    s(A::Dashboards, "Open or create a mini-dashboard", "", "DD", "Navigate"),
    s(A::PinToDashboard, "Pin query or chart to a dashboard", "", "Dp", "Results"),
    s(A::Columns, "Show columns beside the query", "", "us", "View"),
    s(A::Menu, "Actions for the item under the cursor", "right click", "m", "App"),
    s(A::History, "Search query history", "Ctrl+R", "fh", "Query"),
    s(A::Ask, "Ask AI to write a query", "Ctrl+L", "aa", "Query"),
    s(A::Fix, "Fix query error with AI", "", "af", "Query"),
    s(A::Explain, "Explain query with AI", "", "ae", "Query"),
    s(A::ShowThought, "Show what the AI was thinking", "", "at", "Query"),
    s(A::AiDashboard, "AI: Create a dashboard from a description", "", "Da", "Navigate"),
    s(A::AiStepBack, "AI: Go on from the step you changed", "", "ag", "Query"),
    s(A::KeepNote, "AI: Save the note it proposes", "", "am", "Query"),
    s(A::Notes, "AI: Notes about tables and terms", "", "an", "App"),
    s(A::AiData, "AI: Let it read results (on / off)", "", "ar", "App"),
    s(A::AiProvider, "AI: Switch provider or model", "", "ap", "App"),
    s(A::Format, "Format SQL", "F8 / Alt+F", "qf", "Query"),
    s(A::RunCte, "Preview CTE under cursor (LIMIT 1000)", "Ctrl+]", "qC", "Query"),
    s(A::ExpandStar, "Expand SELECT * into columns", "F9", "qe", "Query"),
    s(A::OpenTableAtCursor, "Open table under cursor", "gd / F4", "qt", "Query"),
    s(A::Save, "Save query with a name", "Ctrl+S", "qs", "Query"),
    s(A::SaveFile, "Save query to SQL file", "", "qS", "Query"),
    s(A::SavedFiles, "Open saved SQL file", "", "fq", "Query"),
    s(A::ExternalEditor, "Edit query in $EDITOR", "Ctrl+X Ctrl+E", "qx", "Query"),
    s(A::Complete, "Suggest completions", "Ctrl+Space", "", "Query"),
    s(A::Cheaper, "Make this query cheaper", "click the cost", "q$", "Query"),
    s(A::AddPartitionFilter, "Add partition filter to query", "Alt+P", "qp", "Query"),
    s(A::EditParams, "Edit query @parameters", "", "qP", "Query"),
    s(A::DashCopyMarkdown, "Copy the dashboard as Markdown", "M", "Dy", "Results"),
    s(A::ToggleMouse, "Toggle mouse mode (App / Select text)", "Alt+M", "um", "View"),
    s(A::Find, "Find in query", "Ctrl+F", "q/", "Query"),
    s(A::Replace, "Replace all in query", "Ctrl+H", "qr", "Query"),
    s(A::Comment, "Toggle comment", "Ctrl+/", "qc", "Query"),
    s(A::CopySql, "Copy whole query", "", "qy", "Query"),
    s(A::Projects, "Switch project", "Ctrl+P", "fp", "Navigate"),
    s(A::FindTable, "Find table", "Ctrl+O", "ft", "Navigate"),
    s(A::Jobs, "Job history", "F3", "j", "Navigate"),
    s(A::TabList, "Switch tab", "Ctrl+G", "fb", "Navigate"),
    s(A::Workspaces, "Switch workspace (a group of tabs)", "", "tw", "Navigate"),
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
    s(A::ToggleExplorer, "Pin or unpin the explorer", "Ctrl+B", "ue", "View"),
    s(A::Zoom, "Fullscreen / split current pane", "Alt+Z / z / F11", "uz", "View"),
    s(A::Theme, "Change theme", "", "ut", "View"),
    s(A::ToggleVim, "Toggle vim keys", "", "uv", "View"),
    s(A::ToggleGhost, "Toggle AI ghost text", "", "ug", "View"),
    s(A::Refresh, "Refresh metadata", "r", "ur", "View"),
    s(A::Export, "Export to CSV, Parquet or JSON", "e", "de", "Results"),
    s(A::SaveTable, "Save results to BigQuery table", "W", "dm", "Results"),
    s(A::ScriptJobs, "Statements of a script", "J", "ds", "Results"),
    s(A::LoadAll, "Load all rows", "L", "dl", "Results"),
    s(A::Filters, "Remove one of the filters", "", "dx", "Results"),
    s(A::FacetFilter, "Filter by a list of values", "I", "dF", "Results"),
    s(A::ToggleHeatmap, "Shade numbers as a heatmap", "H", "uh", "View"),
    s(A::RecipeSql, "Turn filters and sorts into SQL", "Q", "dq", "Results"),
    s(A::SavingsVault, "Savings and query activity", "", "u$", "View"),
    s(A::Freq, "Frequency table of column", "F", "df", "Results"),
    s(A::Group, "Group by pinned columns", "A", "dg", "Results"),
    s(A::Describe, "Describe all columns", "D", "dd", "Results"),
    s(A::Chart, "Draw a chart", "t", "dt", "Results"),
    s(A::Compare, "Compare with the last result", "C", "cc", "Compare"),
    s(A::CompareWith, "Compare with another result…", "", "cr", "Compare"),
    s(A::Versus, "Compare with another query in BigQuery", "", "cq", "Compare"),
    s(A::VerifyRefactor, "Verify a refactor: rows, cost and time", "", "cv", "Compare"),
    s(A::SchemaDiff, "Compare the schemas of two tables", "", "cs", "Compare"),
    s(A::Profile, "Column profile panel", "i", "dp", "Results"),
    s(A::GotoColumn, "Go to column", "c", "dc", "Results"),
    s(A::Plan, "Query plan and job details", "p", "di", "Results"),
    s(A::OptimizePlan, "Speed up the slowest stage with AI", "O", "ao", "Query"),
    s(A::CopyAs, "Copy rows as…", "Y", "y", "Results"),
    s(A::CopyTsv, "Copy rows as TSV (for Sheets)", "", "", "Results"),
    s(A::CopyMarkdown, "Copy rows as Markdown", "", "", "Results"),
    s(A::CopyJson, "Copy rows as JSON", "", "", "Results"),
    s(A::CopyIn, "Copy column as SQL IN (…) list", "", "", "Results"),
    s(A::Palette, "Find anything", "Ctrl+K / Ctrl+Shift+P", " ", "App"),
    s(A::Config, "Settings", "", ",", "App"),
    s(A::Help, "Keyboard shortcuts", "F1 / ?", "?", "App"),
    s(A::SetupWizard, "Setup wizard (BigQuery, AI, theme)", "", "", "App"),
    s(A::Tutorial, "Start walkthrough sandbox ($0 sample data)", "", "", "App"),
    s(A::Quit, "Quit", "Ctrl+Q", "Q", "App"),
];

impl Action {
    /// Words people look for that the name does not contain.
    pub fn also(self) -> &'static str {
        match self {
            A::Export => "results download save file excel xlsx",
            A::SaveTable => "materialize destination table write persist overwrite append bq",
            A::ScriptJobs => "browse script child jobs statements declare temp multi",
            A::SavedFiles => "snippet sql folder git file open",
            A::SaveFile => "write sql file git disk snippet",
            A::ExternalEditor => "vim nvim vscode editor external open",
            A::Dashboards => "delete dashboard board monitor kpi tile widgets temp mini",
            A::Workspaces => "named create delete workspace workspaces tab group session switch context project",
            A::Tutorial => "walkthrough onboarding guide learn tour intro help sandbox",
            A::SetupWizard => "setup wizard onboarding first run welcome gcloud ai provider theme vim",
            A::AiStepBack => "ai step edit give back continue pair resume hand over",
            A::Notes => "ai notes knowledge memory remember context learned facts okf folder edit write add definitions",
            A::KeepNote => "ai remember memory learn keep accept note",
            A::AiData => "ai data rows results read access privacy agent investigate budget",
            A::AiProvider => "ai provider claude codex antigravity gemini ollama openai anthropic model connect login switch usage limit quota credits left weekly session",
        A::AiDashboard => "ai mini dashboard preview words board blueprint generate monitor metrics build create",
            A::AddPartitionFilter => "partition filter where date timestamp scan cost cheaper",
            A::EditParams => "parameters params query template form variables",
            A::ToggleMouse => "mouse capture select copy highlight text native terminal",
            A::DashCopyMarkdown => "mini dashboard snapshot markdown share slack copy export summary",
            A::PinToDashboard => "dashboard pin tile widget chart monitor save",
            A::Freq => "count values distinct histogram unique",
            A::Group => "pivot aggregate sum summarise summarize",
            A::Describe => "statistics stats summary null min max mean",
            A::Compare => "sides diff difference changes before after previous run flip switch toggle old new",
            A::Chart => "over time category graph plot line bar trend visualise visualize histogram timeline",
            A::Cheaper => "cost price save money bytes scan reduce lower optimise optimize partition",
            A::Versus => "dimensions diff difference join changes added removed fingerprint key two queries a b versus",
            A::VerifyRefactor => "run side by side verify refactor benchmark compare two queries tabs cost latency speed diff equivalence",
            A::SchemaDiff => "nested structs schema diff ddl compare two tables columns struct partition cluster staging prod",
            A::CompareWith => "diff difference changes before after previous run tab",
            A::Profile => "histogram distribution stats",
            A::CopyAs => "markdown slack sql in unnest csv json tsv clipboard export",
            A::CopyTsv => "excel spreadsheet clipboard",
            A::FacetFilter => "column checkboxes multi select values filter facets in list include exclude",
            A::ToggleHeatmap => "toggle header sparklines heatmap sparkline histogram color shade numeric outlier distribution",
            A::RecipeSql => "results actions to sql recipe compile filter sort generate query visidata",
            A::SavingsVault => "savings vault stats wrapped heatmap money saved bytes streak trophy",
            A::RunCte => "cte step through debug intermediate with preview cursor",
            A::FocusExplorer => "sidebar tree browse schema filter find search",
            A::ToggleExplorer => "projects datasets tables sidebar tree show hide",
            A::WebConsole => "browser ui url link web",
            A::History => "past recent previous open query queries starred saved favourites favorites",
            A::Jobs => "history running queries open query of a job",
            A::Cancel => "stop kill abort",
            A::Format => "prettify beautify indent",
            A::Projects => "change billing account",
            A::Zoom => "fullscreen maximise maximize",
            A::Filters => "list clear remove last filter where drop",
            A::Plan => "execution stages slots explain",
            A::OptimizePlan => "query optimize slow stage skew spill shuffle plan ai performance speed",
            A::ShowThought => "toggle ai thinking reasoning thought trace inspect drawer expand",
            A::Config => "config configuration options preferences toml limit model price url location",
            A::Theme => "colour color dark light",
            A::Refresh => "reload",
            _ => "",
        }
    }
}

/// What the keys of each pane do, for the finder: pane, key, name, synonyms.
pub const PANE_KEYS: &[(&str, &str, &str, &str)] = &[
    ("Grid", "s", "Sort by this column, ascending", "order only off"),
    ("Grid", "S", "Sort by this column, descending", "order reverse only off"),
    ("Grid", "f", "Filter column…", "where search"),
    ("Grid", "=", "Keep only this value", "filter equals where"),
    ("Grid", "-", "Exclude this value", "filter not where"),
    ("Grid", "u", "Undo the last filter, sort or drill-down", "back step reset remove last filter"),
    ("Grid", "/", "Search rows", "find"),
    ("Grid", "P", "Pin or unpin column", "freeze"),
    ("Grid", "x", "Hide column", "remove drop delete"),
    ("Grid", "X", "Show all hidden columns", "unhide"),
    ("Grid", "_", "Fit column to its content", "width resize"),
    ("Grid", ">", "Widen column", "width resize"),
    ("Grid", "<", "Shrink column", "width resize narrow"),
    ("Grid", "{", "Move column left", "reorder"),
    ("Grid", "}", "Move column right", "reorder"),
    ("Grid", "(", "Expand STRUCT into columns", "flatten unnest nested record"),
    ("Grid", "v", "View row vertically", "transpose record detail"),
    ("Grid", "R", "Repeat the filters and sort over every row", "all full bigquery"),
    ("Grid", "m", "Select this row", "mark"),
    ("Grid", "V", "Select a range of rows", "mark visual"),
    ("Grid", "a", "Select all rows", "mark"),
    ("Grid", "o", "Open selected rows as a sheet", "subset"),
    ("Grid", "y", "Copy cell", "yank clipboard"),
    ("Grid", "W", "Save results to a BigQuery table", "materialize destination write"),
    ("Grid", "J", "Browse child statements of a script", "script child jobs"),
    ("Grid", "+", "Add computed column (formula)", "compute formula derive calc expr"),
    ("Chart", "m", "Next measure in the chart", "column number"),
    ("Chart", "a", "Sum, average, lowest or highest", "aggregate mean min max"),
    ("Chart", "x", "Next column along the axis", "dimension category date"),
    ("Chart", "s", "Split into colours by a column", "series breakdown legend"),
    ("Chart", "<", "Finer time: day instead of week", "zoom hour minute"),
    ("Chart", ">", "Coarser time: month instead of week", "zoom quarter year"),
    ("Chart", "t", "Line or bars", "type column"),
    ("Chart", "v", "Show the numbers of the chart", "table data"),
    ("Chart", "y", "Copy the value of this point", "yank clipboard"),
    ("Chart", "Enter", "Show the rows behind this point", "drill"),
    ("Chart", "L", "Toggle log scale on value axis", "logarithmic log10 scale"),
    ("AI chat", "o", "Open the rows the AI got, or choose from several queries", "step result data show"),
    ("AI chat", "s", "Show the steps of this answer", "queries looked work"),
    ("AI chat", "d", "Show the SQL of this answer, or what it changed", "diff difference"),
    ("AI chat", "a", "Apply the SQL of this answer", "use insert accept"),
    ("AI chat", "u", "Take back the SQL of this answer", "revert undo"),
    ("AI chat", "v", "Compare the SQL before and after this answer", "verify refactor"),
    ("AI chat", "y", "Copy this answer", "yank clipboard sql"),
    ("AI chat", "n", "New conversation", "clear reset thread"),
    ("Explorer", "/", "Filter projects, datasets and tables", "search find explorer"),
    ("Explorer", "s", "Query this table", "select"),
    ("Explorer", "p", "Preview rows for free", "sample head"),
    ("Explorer", "t", "Insert the name into the query", "paste"),
    ("Explorer", "y", "Copy the name", "yank clipboard"),
    ("Explorer", "u", "Use this project", "switch"),
    ("Table", "s", "Query this table", "select"),
    ("Table", "2", "Preview rows for free", "sample head data"),
    ("Table", "1", "Show the schema", "columns fields"),
    ("Table", "3", "Show table details", "size partition labels"),
    ("Table", "/", "Filter columns", "search find"),
    ("Table", "y", "Copy the table name", "yank clipboard"),
    ("Jobs", "m", "My jobs or everyone's jobs", "project users"),
    ("Jobs", "f", "Show all, failed or running jobs", "filter errors"),
    ("Jobs", "Enter", "Open the query of this job in a new tab", "view edit"),
    ("Jobs", "x", "Cancel this job", "stop kill"),
    ("Jobs", "y", "Copy the query of this job", "yank clipboard"),
    ("Jobs", "i", "Copy the job ID", "yank clipboard"),
    ("Grid", "Home", "Go to the first column", "start"),
    ("Grid", "$", "Go to the last column", "end"),
    ("Grid", "g", "Go to the first row", "top start"),
    ("Grid", "G", "Go to the last row", "bottom end"),
    ("Grid", "Enter", "Inspect cell, or drill into this group", "open view json"),
    ("Grid", "Alt+s", "Add this column to the sort, ascending", "order multi several then off"),
    ("Grid", "Alt+S", "Add this column to the sort, descending", "order multi several then off"),
    ("Grid", "d", "In a comparison: changes only, or all rows", "same unchanged"),
    ("Grid", "n", "Next match, or next change in a comparison", "search find"),
    ("Grid", "N", "Previous match, or previous change in a comparison", "search find"),
    ("Grid", "*", "Search for this value", "find same"),
    ("Grid", "q", "Leave this view, back to the one before", "return close previous sheet"),
    ("Explorer", "Enter", "Open, expand or collapse", "fold unfold close"),
    ("Explorer", "←", "Collapse, or go to the parent", "fold close up"),
    ("Editor", "Ctrl+Z", "Undo in the query", "revert back"),
    ("Editor", "Ctrl+Y", "Redo in the query", "again"),
    ("Editor", ".", "Repeat the last vim change", "again"),
    ("Editor", "→", "Accept the ghost text", "ai suggestion prediction"),
    ("Editor", "Ctrl+D", "Duplicate line", "copy clone"),
    ("Editor", "Alt+↑", "Move line up", "swap"),
    ("Editor", "Alt+↓", "Move line down", "swap"),
    ("Editor", "Ctrl+A", "Select the whole query", "all"),
    ("Editor", "Ctrl+C", "Copy the selection or line", "yank clipboard"),
    ("Editor", "Ctrl+X", "Cut the selection or line", "delete remove clipboard"),
    ("Editor", "Ctrl+V", "Paste (in vim normal mode, select a block)", "put clipboard insert visual column"),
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
    ("Grid", "s / S", "Sort ascending / descending; again: off"),
    ("Grid", "Alt+s / Alt+S", "Sort by this column too; Option on a Mac"),
    ("Grid", "f", "Filter column: text, >10, !=x, null"),
    ("Grid", "= / -", "Keep / exclude rows with this value"),
    ("Grid", "u", "Undo the last filter, sort or drill-down"),
    ("Grid", "q", "Leave this view, back to the one before"),
    ("Grid", "/ n N", "Search, next, previous"),
    ("Grid", "x / X / P", "Hide column / show all / pin"),
    ("Grid", "_ < >", "Fit, shrink, widen column"),
    ("Grid", "{ }", "Move column left / right"),
    ("Grid", "(", "Expand STRUCT into columns"),
    ("Grid", "v", "View row vertically"),
    ("Grid", "R", "Repeat the filters and sort over every row"),
    ("Grid", "V / m / a", "Select a range / one row / all"),
    ("Grid", "o", "Open selected rows as a sheet"),
    ("Grid", "t", "Draw a chart of the columns under the cursor and pinned"),
    ("Chart", "h l, 0 $", "Move from point to point"),
    ("Chart", "Enter", "Rows behind this point"),
    ("Chart", "m / a", "Next measure / sum, average, lowest, highest"),
    ("Chart", "x / s", "Other column along the axis / split into colours"),
    ("Chart", "< / >", "Finer / coarser time"),
    ("Chart", "t / v", "Line or bars / the numbers as a table"),
    ("Grid", "C", "Compare with last result / switch sides"),
    ("Grid", "n N d", "In a comparison: next, previous change; all rows"),
    ("Grid", "y", "Copy cell"),
    ("AI chat", "↑", "From an empty prompt to the answers and queries; ↓ comes back"),
    ("AI chat", "j k", "Next / previous answer or query"),
    ("AI chat", "Enter / o", "Open the query under the cursor with its result"),
    ("AI chat", "s / d / t", "Show the steps / SQL or changes / thoughts"),
    ("AI chat", "a / u / v", "Apply the SQL / take it back / compare both versions"),
    ("AI chat", "m / e / x", "Save, edit or skip a note it proposes"),
    ("AI chat", "y / n", "Copy the answer / new conversation; answers a question of the AI"),
    ("AI chat", "Esc", "Stop the AI, else back to the query"),
    ("Table", "1 2 3 / Tab", "Schema, preview, details / next page"),
    ("Table", "s", "SELECT from this table in a new tab"),
    ("Table", "/", "Filter columns"),
    ("Table", "y / q", "Copy the name / close"),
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

    /// Texts name keys by hand, so a key that moves would leave them behind.
    #[test]
    fn every_leader_key_named_in_a_text_exists() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = vec![root.join("README.md"), root.join("CLAUDE.md"), root.join("ARCHITECTURE.md")];
        let mut dirs = vec![root.join("src")];
        while let Some(d) = dirs.pop() {
            for f in std::fs::read_dir(d).unwrap().map(|f| f.unwrap().path()) {
                if f.is_dir() { dirs.push(f) } else if matches!(f.extension().and_then(|e| e.to_str()), Some("rs" | "md")) { files.push(f) }
            }
        }
        let mut seen = 0;
        for f in files {
            let text = std::fs::read_to_string(&f).unwrap();
            for (at, _) in text.match_indices("Space ") {
                // `Space d m`, then anything that is not a word.
                let mut keys = String::new();
                let mut rest = &text[at + 6..];
                while let Some(c) = rest.chars().next().filter(|c| c.is_ascii_alphabetic() || "$/".contains(*c)) {
                    let after = rest[1..].chars().next();
                    if after.is_some_and(|c| c.is_alphanumeric()) || keys.len() == 2 {
                        break;
                    }
                    keys.push(c);
                    rest = rest[1..].strip_prefix(' ').unwrap_or("");
                }
                if keys.is_empty() {
                    continue;
                }
                seen += 1;
                let known = SPECS.iter().any(|s| s.leader == keys) || LEADERS.iter().any(|l| l.0.to_string() == keys);
                assert!(known, "Space {keys} in {}", f.display());
            }
        }
        assert!(seen > 20, "{seen}");
    }

    #[test]
    fn keys_that_moved_lead_to_a_command() {
        for (old, new) in MOVED {
            assert!(SPECS.iter().any(|s| s.leader == *new), "{new}");
            assert!(!SPECS.iter().any(|s| s.leader.starts_with(old)), "{old} is in use");
        }
    }
}
