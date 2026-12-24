//! Tree-sitter syntax highlighting for the languages rano ships grammars
//! for. `refresh` re-parses the whole buffer; [`Stream`] is the same grammars
//! for a document that only ever grows, reusing the unchanged prefix.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use tree_sitter::{
    InputEdit, Language, Parser, Point as TsPoint, Query, QueryCursor, Range, StreamingIterator,
    Tree,
};
use tree_sitter_language::LanguageFn;

use crate::buffer::{Buffer, Pos};
use crate::render::Style;
use crate::style::Role;

// tree-sitter-dockerfile is vendored and binds tree-sitter 0.20; pulling the
// crate in would link the 0.20 C runtime alongside 0.27's. The grammar is
// ABI-14, so the symbol is declared here against the 0.27 runtime.
// tree-sitter-aql is vendored for a different reason: it is not on crates.io and
// `deny.toml` admits no git source. Its parser is ABI-15.
unsafe extern "C" {
    fn tree_sitter_dockerfile() -> *const ();
    fn tree_sitter_aql() -> *const ();
}

/// The columnar system databases, styled without a grammar.
pub mod columns;
/// Language names, generated from linguist.
pub mod linguist;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lang {
    Rust,
    Go,
    Bash,
    Python,
    C,
    Cpp,
    Json,
    CommonLisp,
    JavaScript,
    TypeScript,
    Tsx,
    Markdown,
    /// The inline half of markdown, fed the ranges the block grammar marks as
    /// inline content. Never detected from a path.
    MarkdownInline,
    Toml,
    Yaml,
    Html,
    Css,
    Lua,
    Ruby,
    Php,
    Java,
    Make,
    Dockerfile,
    Ini,
    /// The columnar system databases — `fstab`, `passwd` and their kin. No
    /// grammar: [`columns::grid`] styles them.
    Columns(columns::Format),
    Diff,
    Elisp,
    Scheme,
    Sql,
    Clojure,
    Aql,
    CSharp,
    Swift,
    Scala,
    PowerShell,
    Elixir,
    Kotlin,
    Haskell,
    Hcl,
    Nix,
    Solidity,
    Zig,
    R,
    Dart,
    Ocaml,
    Objc,
    Protobuf,
    Xml,
    Cmake,
    Regex,
    Julia,
    Erlang,
    Graphql,
    /// OpenSCAD's `.scad` modelling language.
    OpenScad,
}

impl Lang {
    /// Language for an info-string token (a fence, `lang=`, `--lang`): its
    /// own table, not [`detect`]'s. Case-insensitive, first word only;
    /// `None` when no grammar matches, so the caller shows plain text.
    pub fn from_token(token: &str) -> Option<Lang> {
        let word = token
            .split(',')
            .next()
            .unwrap_or("")
            .split_whitespace()
            .next()
            .unwrap_or("");
        match word.to_ascii_lowercase().as_str() {
            "rust" | "rs" => Some(Lang::Rust),
            "go" | "golang" => Some(Lang::Go),
            "sh" | "bash" | "shell" | "zsh" => Some(Lang::Bash),
            "py" | "python" | "python2" | "python3" => Some(Lang::Python),
            // Both readings of a bare `c` want the C grammar.
            "c" | "h" => Some(Lang::C),
            "cpp" | "c++" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => Some(Lang::Cpp),
            "json" => Some(Lang::Json),
            "lisp" | "cl" | "commonlisp" | "common-lisp" => Some(Lang::CommonLisp),
            "elisp" | "emacs-lisp" | "el" => Some(Lang::Elisp),
            "js" | "jsx" | "javascript" | "mjs" | "node" => Some(Lang::JavaScript),
            "ts" | "typescript" | "mts" | "cts" => Some(Lang::TypeScript),
            "tsx" => Some(Lang::Tsx),
            // The inline grammar is not what a fence means; see `MarkdownInline`.
            "md" | "markdown" | "gfm" => Some(Lang::Markdown),
            "toml" => Some(Lang::Toml),
            "yaml" | "yml" => Some(Lang::Yaml),
            // XML has a grammar of its own now; only the HTML spellings stay here.
            "html" | "htm" | "xhtml" | "svg" => Some(Lang::Html),
            "xml" => Some(Lang::Xml),
            "css" => Some(Lang::Css),
            "lua" => Some(Lang::Lua),
            "rb" | "ruby" => Some(Lang::Ruby),
            "php" => Some(Lang::Php),
            "java" => Some(Lang::Java),
            "make" | "makefile" | "gnumakefile" => Some(Lang::Make),
            "dockerfile" | "docker" => Some(Lang::Dockerfile),
            "ini" | "cfg" | "conf" | "properties" | "editorconfig" => Some(Lang::Ini),
            "diff" | "patch" | "udiff" => Some(Lang::Diff),
            "scm" | "scheme" | "ss" | "rkt" => Some(Lang::Scheme),
            "sql" | "psql" | "mysql" | "plpgsql" => Some(Lang::Sql),
            "clj" | "cljs" | "cljc" | "edn" | "clojure" => Some(Lang::Clojure),
            "aql" => Some(Lang::Aql),
            "cs" | "csharp" | "c#" => Some(Lang::CSharp),
            "swift" => Some(Lang::Swift),
            "scala" | "sc" => Some(Lang::Scala),
            "powershell" | "pwsh" | "ps1" => Some(Lang::PowerShell),
            "elixir" | "ex" | "exs" => Some(Lang::Elixir),
            "kotlin" | "kt" | "kts" => Some(Lang::Kotlin),
            "haskell" | "hs" => Some(Lang::Haskell),
            "hcl" | "terraform" | "tf" => Some(Lang::Hcl),
            "nix" => Some(Lang::Nix),
            "solidity" | "sol" => Some(Lang::Solidity),
            "zig" => Some(Lang::Zig),
            "r" => Some(Lang::R),
            "dart" => Some(Lang::Dart),
            "ocaml" | "ml" | "mli" => Some(Lang::Ocaml),
            "objc" | "objective-c" | "objectivec" => Some(Lang::Objc),
            "proto" | "protobuf" => Some(Lang::Protobuf),
            "cmake" => Some(Lang::Cmake),
            "regex" | "regexp" => Some(Lang::Regex),
            "julia" | "jl" => Some(Lang::Julia),
            "erlang" | "erl" => Some(Lang::Erlang),
            "graphql" | "gql" => Some(Lang::Graphql),
            "openscad" | "scad" => Some(Lang::OpenScad),
            _ => None,
        }
    }

    /// The language's name as a reader should see it: the fence spelling,
    /// lowercase. `from_token` answers every one of these names.
    pub fn name(self) -> &'static str {
        match self {
            Lang::Rust => "rust",
            Lang::Go => "go",
            Lang::Bash => "bash",
            Lang::Python => "python",
            Lang::C => "c",
            Lang::Cpp => "cpp",
            Lang::Json => "json",
            Lang::CommonLisp => "commonlisp",
            Lang::JavaScript => "javascript",
            Lang::TypeScript => "typescript",
            Lang::Tsx => "tsx",
            Lang::Markdown => "markdown",
            Lang::MarkdownInline => "markdown-inline",
            Lang::Toml => "toml",
            Lang::Yaml => "yaml",
            Lang::Html => "html",
            Lang::Css => "css",
            Lang::Lua => "lua",
            Lang::Ruby => "ruby",
            Lang::Php => "php",
            Lang::Java => "java",
            Lang::Make => "make",
            Lang::Dockerfile => "dockerfile",
            Lang::Ini => "ini",
            Lang::Columns(f) => f.name(),
            Lang::Diff => "diff",
            Lang::Elisp => "elisp",
            Lang::Scheme => "scheme",
            Lang::Sql => "sql",
            Lang::Clojure => "clojure",
            Lang::Aql => "aql",
            Lang::CSharp => "csharp",
            Lang::Swift => "swift",
            Lang::Scala => "scala",
            Lang::PowerShell => "powershell",
            Lang::Elixir => "elixir",
            Lang::Kotlin => "kotlin",
            Lang::Haskell => "haskell",
            Lang::Hcl => "hcl",
            Lang::Nix => "nix",
            Lang::Solidity => "solidity",
            Lang::Zig => "zig",
            Lang::R => "r",
            Lang::Dart => "dart",
            Lang::Ocaml => "ocaml",
            Lang::Objc => "objc",
            Lang::Protobuf => "protobuf",
            Lang::Xml => "xml",
            Lang::Cmake => "cmake",
            Lang::Regex => "regex",
            Lang::Julia => "julia",
            Lang::Erlang => "erlang",
            Lang::Graphql => "graphql",
            Lang::OpenScad => "openscad",
        }
    }

    pub(crate) fn language(self) -> Language {
        match self {
            Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
            Lang::Go => tree_sitter_go::LANGUAGE.into(),
            Lang::Bash => tree_sitter_bash::LANGUAGE.into(),
            Lang::Python => tree_sitter_python::LANGUAGE.into(),
            Lang::C => tree_sitter_c::LANGUAGE.into(),
            Lang::Cpp => tree_sitter_cpp::LANGUAGE.into(),
            Lang::Json => tree_sitter_json::LANGUAGE.into(),
            Lang::CommonLisp => tree_sitter_commonlisp::LANGUAGE_COMMONLISP.into(),
            Lang::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
            Lang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Lang::Markdown => tree_sitter_md::LANGUAGE.into(),
            Lang::MarkdownInline => tree_sitter_md::INLINE_LANGUAGE.into(),
            Lang::Toml => tree_sitter_toml_ng::LANGUAGE.into(),
            Lang::Yaml => tree_sitter_yaml::LANGUAGE.into(),
            Lang::Html => tree_sitter_html::LANGUAGE.into(),
            Lang::Css => tree_sitter_css::LANGUAGE.into(),
            Lang::Lua => tree_sitter_lua::LANGUAGE.into(),
            Lang::Ruby => tree_sitter_ruby::LANGUAGE.into(),
            Lang::Php => tree_sitter_php::LANGUAGE_PHP.into(),
            Lang::Java => tree_sitter_java::LANGUAGE.into(),
            Lang::Make => tree_sitter_make::LANGUAGE.into(),
            Lang::Dockerfile => unsafe {
                Language::new(LanguageFn::from_raw(tree_sitter_dockerfile))
            },
            Lang::Ini => tree_sitter_ini::LANGUAGE.into(),
            // No grammar: styled by [`columns::grid`], never parsed. Ini stands in
            // so the signature stays total; its empty query colours nothing.
            Lang::Columns(_) => tree_sitter_ini::LANGUAGE.into(),
            Lang::Diff => tree_sitter_diff::LANGUAGE.into(),
            Lang::Elisp => tree_sitter_elisp::LANGUAGE.into(),
            Lang::Scheme => tree_sitter_scheme::LANGUAGE.into(),
            Lang::Sql => tree_sitter_sequel::LANGUAGE.into(),
            Lang::Clojure => tree_sitter_clojure_orchard::LANGUAGE.into(),
            Lang::Aql => unsafe { Language::new(LanguageFn::from_raw(tree_sitter_aql)) },
            Lang::CSharp => tree_sitter_c_sharp::LANGUAGE.into(),
            Lang::Swift => tree_sitter_swift::LANGUAGE.into(),
            Lang::Scala => tree_sitter_scala::LANGUAGE.into(),
            Lang::PowerShell => tree_sitter_powershell::LANGUAGE.into(),
            Lang::Elixir => tree_sitter_elixir::LANGUAGE.into(),
            Lang::Kotlin => tree_sitter_kotlin_ng::LANGUAGE.into(),
            Lang::Haskell => tree_sitter_haskell::LANGUAGE.into(),
            Lang::Hcl => tree_sitter_hcl::LANGUAGE.into(),
            Lang::Nix => tree_sitter_nix::LANGUAGE.into(),
            Lang::Solidity => tree_sitter_solidity::LANGUAGE.into(),
            Lang::Zig => tree_sitter_zig::LANGUAGE.into(),
            Lang::R => tree_sitter_r::LANGUAGE.into(),
            Lang::Dart => tree_sitter_dart::LANGUAGE.into(),
            Lang::Ocaml => tree_sitter_ocaml::LANGUAGE_OCAML.into(),
            Lang::Objc => tree_sitter_objc::LANGUAGE.into(),
            Lang::Protobuf => tree_sitter_proto::LANGUAGE.into(),
            Lang::Xml => tree_sitter_xml::LANGUAGE_XML.into(),
            Lang::Cmake => tree_sitter_cmake::LANGUAGE.into(),
            Lang::Regex => tree_sitter_regex::LANGUAGE.into(),
            Lang::Julia => tree_sitter_julia::LANGUAGE.into(),
            Lang::Erlang => tree_sitter_erlang::LANGUAGE.into(),
            Lang::Graphql => tree_sitter_graphql::LANGUAGE.into(),
            Lang::OpenScad => tree_sitter_openscad::LANGUAGE.into(),
        }
    }
}

/// What a buffer's language is, and who decided — a guess must be overridable
/// or it is permanent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Detected,
    Lang(Lang),
    /// Plain text, and do not look again.
    Plain,
}

impl Mode {
    /// The name a status line and the mode prompt show.
    pub fn name(self) -> &'static str {
        match self {
            Mode::Detected => "auto",
            Mode::Lang(l) => l.name(),
            Mode::Plain => "plain",
        }
    }
}

impl Lang {
    /// Every language a person can name. `MarkdownInline` is not a buffer's
    /// language and `Columns` names itself by format.
    pub const NAMED: &'static [Lang] = &[
        Lang::Rust,
        Lang::Go,
        Lang::Bash,
        Lang::Python,
        Lang::C,
        Lang::Cpp,
        Lang::Json,
        Lang::CommonLisp,
        Lang::JavaScript,
        Lang::TypeScript,
        Lang::Tsx,
        Lang::Markdown,
        Lang::Toml,
        Lang::Yaml,
        Lang::Html,
        Lang::Css,
        Lang::Lua,
        Lang::Ruby,
        Lang::Php,
        Lang::Java,
        Lang::Make,
        Lang::Dockerfile,
        Lang::Ini,
        Lang::Diff,
        Lang::Elisp,
        Lang::Scheme,
        Lang::Sql,
        Lang::Clojure,
        Lang::Aql,
        Lang::CSharp,
        Lang::Swift,
        Lang::Scala,
        Lang::PowerShell,
        Lang::Elixir,
        Lang::Kotlin,
        Lang::Haskell,
        Lang::Hcl,
        Lang::Nix,
        Lang::Solidity,
        Lang::Zig,
        Lang::R,
        Lang::Dart,
        Lang::Ocaml,
        Lang::Objc,
        Lang::Protobuf,
        Lang::Xml,
        Lang::Cmake,
        Lang::Regex,
        Lang::Julia,
        Lang::Erlang,
        Lang::Graphql,
        Lang::OpenScad,
    ];

    /// The language a person typed — `rust`, `ini`, `fstab` — or `None`.
    pub fn from_name(name: &str) -> Option<Lang> {
        let want = name.trim().to_ascii_lowercase();
        if let Some(l) = Self::NAMED.iter().copied().find(|l| l.name() == want) {
            return Some(l);
        }
        columns::detect_format(Path::new(&want)).map(Lang::Columns)
    }

    fn query(self) -> &'static str {
        match self {
            Lang::Rust => tree_sitter_rust::HIGHLIGHTS_QUERY,
            Lang::Go => tree_sitter_go::HIGHLIGHTS_QUERY,
            Lang::Bash => tree_sitter_bash::HIGHLIGHT_QUERY,
            Lang::Python => tree_sitter_python::HIGHLIGHTS_QUERY,
            Lang::C => tree_sitter_c::HIGHLIGHT_QUERY,
            Lang::Cpp => CPP_HIGHLIGHTS_QUERY.as_str(),
            Lang::Json => tree_sitter_json::HIGHLIGHTS_QUERY,
            Lang::CommonLisp => COMMONLISP_HIGHLIGHTS_QUERY,
            Lang::JavaScript => JS_HIGHLIGHTS_QUERY.as_str(),
            Lang::TypeScript => TS_HIGHLIGHTS_QUERY.as_str(),
            Lang::Tsx => TSX_HIGHLIGHTS_QUERY.as_str(),
            Lang::Markdown => MARKDOWN_HIGHLIGHTS_QUERY,
            Lang::MarkdownInline => MARKDOWN_INLINE_HIGHLIGHTS_QUERY.as_str(),
            Lang::Toml => tree_sitter_toml_ng::HIGHLIGHTS_QUERY,
            Lang::Yaml => tree_sitter_yaml::HIGHLIGHTS_QUERY,
            Lang::Html => tree_sitter_html::HIGHLIGHTS_QUERY,
            Lang::Css => tree_sitter_css::HIGHLIGHTS_QUERY,
            Lang::Lua => tree_sitter_lua::HIGHLIGHTS_QUERY,
            Lang::Ruby => tree_sitter_ruby::HIGHLIGHTS_QUERY,
            Lang::Php => tree_sitter_php::HIGHLIGHTS_QUERY,
            Lang::Java => tree_sitter_java::HIGHLIGHTS_QUERY,
            Lang::Make => MAKE_HIGHLIGHTS_QUERY.as_str(),
            Lang::Dockerfile => DOCKERFILE_HIGHLIGHTS_QUERY,
            Lang::Ini => tree_sitter_ini::HIGHLIGHTS_QUERY,
            Lang::Columns(_) => "",
            Lang::Diff => DIFF_HIGHLIGHTS_QUERY,
            Lang::Elisp => ELISP_HIGHLIGHTS_QUERY.as_str(),
            Lang::Scheme => tree_sitter_scheme::HIGHLIGHTS_QUERY,
            Lang::Sql => tree_sitter_sequel::HIGHLIGHTS_QUERY,
            Lang::Clojure => CLOJURE_HIGHLIGHTS_QUERY.as_str(),
            Lang::Aql => AQL_HIGHLIGHTS_QUERY,
            Lang::CSharp => tree_sitter_c_sharp::HIGHLIGHTS_QUERY,
            Lang::Swift => tree_sitter_swift::HIGHLIGHTS_QUERY,
            Lang::Scala => SCALA_HIGHLIGHTS_QUERY.as_str(),
            Lang::PowerShell => tree_sitter_powershell::HIGHLIGHTS_QUERY,
            Lang::Elixir => tree_sitter_elixir::HIGHLIGHTS_QUERY,
            Lang::Kotlin => KOTLIN_HIGHLIGHTS_QUERY,
            Lang::Haskell => tree_sitter_haskell::HIGHLIGHTS_QUERY,
            Lang::Hcl => HCL_HIGHLIGHTS_QUERY,
            Lang::Nix => tree_sitter_nix::HIGHLIGHTS_QUERY,
            Lang::Solidity => SOLIDITY_HIGHLIGHTS_QUERY.as_str(),
            Lang::Zig => tree_sitter_zig::HIGHLIGHTS_QUERY,
            Lang::R => tree_sitter_r::HIGHLIGHTS_QUERY,
            Lang::Dart => tree_sitter_dart::HIGHLIGHTS_QUERY,
            Lang::Ocaml => tree_sitter_ocaml::HIGHLIGHTS_QUERY,
            Lang::Objc => OBJC_HIGHLIGHTS_QUERY.as_str(),
            Lang::Protobuf => tree_sitter_proto::HIGHLIGHTS_QUERY,
            // Singular in the crate: `XML_HIGHLIGHT_QUERY`.
            Lang::Xml => tree_sitter_xml::XML_HIGHLIGHT_QUERY,
            Lang::Cmake => tree_sitter_cmake::HIGHLIGHTS_QUERY,
            Lang::Regex => tree_sitter_regex::HIGHLIGHTS_QUERY,
            Lang::Julia => JULIA_HIGHLIGHTS_QUERY,
            Lang::Erlang => ERLANG_HIGHLIGHTS_QUERY.as_str(),
            Lang::Graphql => GRAPHQL_HIGHLIGHTS_QUERY,
            Lang::OpenScad => OPENSCAD_HIGHLIGHTS_QUERY,
        }
    }
}

/// C++ = the crate's query plus rano's own. The crate's carries a handful of nodes only -
/// `new` and friends, a few keyword words, `auto`, a raw string - and its function rules
/// need a qualified name, so comments, plain strings, numbers, ordinary calls and plain
/// declarators all came out as plain text.
static CPP_HIGHLIGHTS_QUERY: LazyLock<String> = LazyLock::new(|| {
    format!(
        "{}\n{}",
        tree_sitter_cpp::HIGHLIGHT_QUERY,
        r##"
(comment) @comment
(string_literal) @string
(char_literal) @string
(escape_sequence) @escape
(number_literal) @number

[(true) (false)] @constant
((identifier) @constant
 (#match? @constant "^[A-Z][A-Z0-9_]+$"))
; `NULL` and `nullptr` are both the grammar's `null` node; the crate's rule
; matches only the `nullptr` spelling.
(null) @constant

; A member access is a property; put this before the call rules so a method
; call's field_identifier stays a function.
(field_expression field: (field_identifier) @property)
(function_declarator declarator: (identifier) @function)
(function_declarator declarator: (field_identifier) @function)
(call_expression function: (identifier) @function)
(call_expression function: (field_expression field: (field_identifier) @function))

(type_identifier) @type
(primitive_type) @type
; A primitive type the parser saw as an identifier (inside an error recovery,
; as `V8_EXPORT const char* f` parses `char`).
((identifier) @type
 (#any-of? @type "bool" "char" "char8_t" "char16_t" "char32_t"
  "double" "float" "int" "long" "short" "signed" "unsigned" "void" "wchar_t"))
(namespace_alias_definition name: (namespace_identifier) @type)
(qualified_identifier scope: (namespace_identifier) @type)
(qualified_identifier "::" @operator)

(preproc_include) @include
(preproc_def name: (identifier) @constant)
(preproc_function_def name: (identifier) @constant)
(preproc_ifdef name: (identifier) @constant)
(preproc_elifdef name: (identifier) @constant)
(preproc_call directive: (preproc_directive) @preproc)
; A macro body is one `preproc_arg` token; only a bare number is safe to
; colour as one.
((preproc_arg) @number
 (#match? @number "^[0-9]+$"))
(preproc_params (identifier) @variable)
; A conditional node spans its whole body, so capture the directive tokens; a
; node capture paints every uncaptured character of the body as @preproc.
[
  "#define"
  "#if" "#ifdef" "#ifndef" "#else" "#elif" "#elifdef" "#elifndef" "#endif"
] @preproc

[
  "const" "static" "struct" "union" "enum" "typedef" "return" "if" "else"
  "for" "while" "do" "switch" "case" "default" "break" "continue" "goto"
  "sizeof" "operator" "new" "delete" "public" "private" "protected"
  "class" "namespace" "using" "template" "typename" "virtual" "override"
  "final" "explicit" "friend" "mutable" "inline" "extern" "constexpr"
  "noexcept" "throw" "try" "catch" "register" "volatile" "unsigned"
  "signed" "short" "long" "decltype" "co_await" "co_return" "co_yield"
  "requires" "concept" "constinit" "consteval" "alignas" "alignof" "asm"
  "thread_local" "static_assert" "and" "or" "not" "xor" "bitand" "bitor"
  "compl" "and_eq" "or_eq" "xor_eq" "not_eq"
] @keyword
"##
    )
});

/// Objective-C = the C query (which the crate's `; inherits: c` leaves to the
/// editor, and rano does not apply inheritance) plus the crate's ObjC query and
/// rano's own supplement. The crate's `(identifier) @property` rule uses the
/// nvim-only `#has-ancestor?` predicate, which tree-sitter ignores - matching
/// every identifier - so that rule is dropped. The C query's `@variable` and
/// `@property` defaults for identifiers and struct fields are dropped too:
/// plain identifiers need no capture, and `property` draws as a number.
static OBJC_HIGHLIGHTS_QUERY: LazyLock<String> = LazyLock::new(|| {
    let c = tree_sitter_c::HIGHLIGHT_QUERY
        .lines()
        .filter(|line| {
            let line = line.trim();
            line != "(identifier) @variable" && line != "(field_identifier) @property"
        })
        .collect::<Vec<_>>()
        .join("\n");
    let objc = tree_sitter_objc::HIGHLIGHTS_QUERY
        .lines()
        .filter(|line| {
            let line = line.trim();
            !line.contains("#has-ancestor?") && !line.starts_with("((identifier) @property")
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "{}\n{}\n{}",
        c,
        objc,
        r##"
; rano's Objective-C supplement on top of the C and crate queries.
(preproc_def name: (identifier) @constant)
(preproc_ifdef name: (identifier) @constant)
(preproc_elifdef name: (identifier) @constant)
(preproc_params (identifier) @variable)
((preproc_arg) @number
 (#match? @number "^[0-9]+$"))
"##
    )
});

/// Emacs Lisp = the crate's query plus rano's own: the dotted-pair dot and
/// face symbols, which the grammar parses as ordinary symbols.
static ELISP_HIGHLIGHTS_QUERY: LazyLock<String> = LazyLock::new(|| {
    format!(
        "{}\n{}",
        tree_sitter_elisp::HIGHLIGHTS_QUERY,
        r##"
; A dotted pair's dot is a `symbol` in this grammar (there is no dot token);
; match its text, as GitHub colours it a keyword.
((symbol) @keyword
 (#any-of? @keyword "."))

; Face variables (`font-lock-keyword-face`, ...) are ordinary symbols too.
((symbol) @constant
 (#match? @constant "-face$"))

; `define-...` macros (define-derived-mode, ...) are symbols the grammar
; does not list as keywords; colour the head of the list as a function.
((list . (symbol) @function)
 (#match? @function "^define-"))
"##
    )
});

/// Erlang = the crate's query plus rano's own. `?MODULE` and `??X` capture
/// the macro name but leave the `?` an anonymous token the crate's query
/// never reaches.
static ERLANG_HIGHLIGHTS_QUERY: LazyLock<String> = LazyLock::new(|| {
    format!(
        "{}\n{}",
        tree_sitter_erlang::HIGHLIGHTS_QUERY,
        r##"
(macro_call_expr "?" @keyword)
(macro_string "?" @keyword)
"##
    )
});

/// JavaScript = the crate's main query plus its JSX addendum; the crate
/// exports both but no combined one.
static JS_HIGHLIGHTS_QUERY: LazyLock<String> = LazyLock::new(|| {
    format!(
        "{}\n{}",
        tree_sitter_javascript::HIGHLIGHT_QUERY,
        tree_sitter_javascript::JSX_HIGHLIGHT_QUERY
    )
});

/// TypeScript = the JavaScript query (whose node names the TS grammar is a
/// superset of — it supplies the common keywords the TypeScript crate's
/// query assumes are already applied) plus the TypeScript query with the
/// TS-specific nodes.
static TS_HIGHLIGHTS_QUERY: LazyLock<String> = LazyLock::new(|| {
    format!(
        "{}\n{}",
        tree_sitter_javascript::HIGHLIGHT_QUERY,
        tree_sitter_typescript::HIGHLIGHTS_QUERY
    )
});

/// TSX = the TypeScript query plus the JavaScript crate's JSX addendum. The
/// JSX node names do not exist in the TypeScript grammar, so including the
/// addendum in [`TS_HIGHLIGHTS_QUERY`] makes the whole query fail to compile.
static TSX_HIGHLIGHTS_QUERY: LazyLock<String> = LazyLock::new(|| {
    format!(
        "{}\n{}\n{}",
        tree_sitter_javascript::HIGHLIGHT_QUERY,
        tree_sitter_typescript::HIGHLIGHTS_QUERY,
        tree_sitter_javascript::JSX_HIGHLIGHT_QUERY
    )
});

/// Make = the crate's query plus rano's own. Inside a conditional a
/// tab-indented line is parsed as a recipe line's `shell_text`, so `# ...`
/// there never reaches the crate's `(comment)` rule; a shell comment is a
/// make comment too.
static MAKE_HIGHLIGHTS_QUERY: LazyLock<String> = LazyLock::new(|| {
    format!(
        "{}\n{}",
        tree_sitter_make::HIGHLIGHTS_QUERY,
        r##"
((shell_text) @comment
 (#match? @comment "^\s*#"))
"##
    )
});

/// Scala = the crate's query plus rano's own: the assignment `=` is an
/// anonymous token the crate leaves uncaptured, and a dotted package or import
/// path is a flat list of identifiers its field match captures only the first
/// of.
static SCALA_HIGHLIGHTS_QUERY: LazyLock<String> = LazyLock::new(|| {
    format!(
        "{}\n{}",
        tree_sitter_scala::HIGHLIGHTS_QUERY,
        r##"
"=" @keyword

((package_identifier (identifier) @type)
 (#match? @type "^[a-z_]"))
((import_declaration (identifier) @type)
 (#match? @type "^[a-z_]"))
(namespace_wildcard) @type
"##
    )
});

/// Clojure = the crate's query (literals, comments, reader macros) plus
/// rano's own supplement: the crate ships nothing for symbols, so call
/// heads and collection brackets would render uncoloured.
static CLOJURE_HIGHLIGHTS_QUERY: LazyLock<String> = LazyLock::new(|| {
    format!(
        "{}\n{}",
        tree_sitter_clojure_orchard::HIGHLIGHTS_QUERY,
        r##"
; Plain symbols. `theme` has no "variable" entry, so the editor leaves
; them uncoloured; the more specific patterns below override this one.
(sym_lit) @variable

; The head of a list names the call. Defining and flow-control heads are
; keywords; any other head is a function. The anchor makes the pattern
; match the first child only, so arguments stay plain.
(list_lit . (sym_lit) @function)
((list_lit . (sym_lit) @keyword)
 (#any-of? @keyword
  "def" "defn" "defn-" "defmacro" "defonce" "defmulti" "defmethod"
  "defprotocol" "defrecord" "deftype" "definterface" "defstruct" "ns"
  "fn" "let" "letfn" "loop" "recur" "if" "if-let" "if-not" "if-some"
  "when" "when-let" "when-not" "when-first" "cond" "condp" "case" "do"
  "doto" "try" "catch" "finally" "throw" "quote" "var" "new" "set!"
  "binding" "with-open" "with-redefs" "doseq" "dotimes" "while"
  "declare" "require" "import" "use" "refer" "as->" "comment"))

; The name a function-ish definition binds: the symbol immediately after
; the head (defn name …). Anchored, so a docstring or the body is not
; swept in.
((list_lit . (sym_lit) @keyword . (sym_lit) @function)
 (#any-of? @keyword
  "defn" "defn-" "defmacro" "defonce" "defmulti" "defmethod"
  "defprotocol" "defrecord" "deftype" "definterface"))

; Collection brackets. The parens are left to the reader-macro captures
; above; quoting forms (` @ # etc.) are operators there.
["[" "]" "{" "}"] @punctuation.bracket
"##
    )
});

/// AQL highlights: the query vendored beside the grammar, read from the file so a
/// re-vendor carries its query with it.
const AQL_HIGHLIGHTS_QUERY: &str = include_str!("../vendor/tree-sitter-aql/highlights.scm");

/// Kotlin highlights: the grammar crate ships no query, so nvim-treesitter's is
/// vendored beside the README naming its source.
const KOTLIN_HIGHLIGHTS_QUERY: &str = include_str!("../vendor/queries/kotlin.scm");

/// HCL highlights: same, the grammar crate ships no query const.
const HCL_HIGHLIGHTS_QUERY: &str = include_str!("../vendor/queries/hcl.scm");

/// Solidity highlights: the crate's `HIGHLIGHT_QUERY` with its one unparseable line
/// dropped (an anchor after a capture inside `struct_expression type: ...`, which
/// tree-sitter 0.27's query parser rejects); without it the whole query is dead.
static SOLIDITY_HIGHLIGHTS_QUERY: LazyLock<String> = LazyLock::new(|| {
    tree_sitter_solidity::HIGHLIGHT_QUERY
        .lines()
        .filter(|line| !line.starts_with("(struct_expression type:"))
        .collect::<Vec<_>>()
        .join("\n")
});
/// Julia highlights, vendored from the crate's `queries/highlights.scm`: it ships
/// the file but exports only `LANGUAGE`. Source and licence in `vendor/queries/`.
const JULIA_HIGHLIGHTS_QUERY: &str = include_str!("../vendor/queries/julia.scm");

/// GraphQL highlights, written for the grammar: `tree-sitter-graphql` ships no
/// `queries/` directory at all. See `vendor/queries/README.md`.
const GRAPHQL_HIGHLIGHTS_QUERY: &str = include_str!("../vendor/queries/graphql.scm");

/// OpenSCAD highlights, vendored from `tree-sitter-openscad-ng` 0.7.1's
/// `queries/highlights.scm`: the crate ships the file but its `HIGHLIGHTS_QUERY`
/// const is behind a `cfg` no feature turns on. Source and edits in
/// `vendor/queries/README.md`.
const OPENSCAD_HIGHLIGHTS_QUERY: &str = include_str!("../vendor/queries/openscad.scm");

/// Dockerfile highlights, vendored verbatim from the grammar crate (it
/// ships the file but exports no const for it).
const DOCKERFILE_HIGHLIGHTS_QUERY: &str = r##"
[
	"FROM"
	"AS"
	"RUN"
	"CMD"
	"LABEL"
	"EXPOSE"
	"ENV"
	"ADD"
	"COPY"
	"ENTRYPOINT"
	"VOLUME"
	"USER"
	"WORKDIR"
	"ARG"
	"ONBUILD"
	"STOPSIGNAL"
	"HEALTHCHECK"
	"SHELL"
	"MAINTAINER"
	"CROSS_BUILD"
	(heredoc_marker)
	(heredoc_end)
] @keyword

[
	":"
	"@"
] @operator

(comment) @comment


(image_spec
	(image_tag
		":" @punctuation.special)
	(image_digest
		"@" @punctuation.special))

[
	(double_quoted_string)
	(single_quoted_string)
	(json_string)
	(heredoc_line)
] @string

(expansion
  [
	"$"
	"{"
	"}"
  ] @punctuation.special
) @none

((variable) @constant
 (#match? @constant "^[A-Z][A-Z_0-9]*$"))
"##;

/// Markdown's block-half highlights query, rano's own: the grammar crate's
/// uses capture names [`theme`] does not map. Inline content belongs to the
/// other grammar (see [`markdown_inline_ranges`]).
const MARKDOWN_HIGHLIGHTS_QUERY: &str = r##"
; Headings: markers purple, text yellow.
(atx_h1_marker) @keyword
(atx_h2_marker) @keyword
(atx_h3_marker) @keyword
(atx_h4_marker) @keyword
(atx_h5_marker) @keyword
(atx_h6_marker) @keyword
(setext_h1_underline) @keyword
(setext_h2_underline) @keyword
(atx_heading (inline) @type)
(setext_heading (paragraph) @type)

(thematic_break) @comment

; Structure markers: fences, quotes, tables, lists.
(fenced_code_block_delimiter) @punctuation.bracket
(block_quote_marker) @punctuation.bracket
(pipe_table_delimiter_row) @punctuation.bracket
(list_marker_plus) @punctuation.bracket
(list_marker_minus) @punctuation.bracket
(list_marker_star) @punctuation.bracket
(list_marker_dot) @punctuation.bracket
(list_marker_parenthesis) @punctuation.bracket
(task_list_marker_checked) @punctuation.bracket
(task_list_marker_unchecked) @punctuation.bracket

; Fenced-code info string (```yaml and friends).
(info_string) @attribute

; Code itself, so a fence reads as code and not as prose (nano colours the
; whole block; there is no injection grammar here to colour it by language).
(code_fence_content) @text.literal
(indented_code_block) @text.literal

; Raw HTML in the document.
(html_block) @tag

; Link reference definitions.
(link_destination) @property
(link_title) @string
(link_label) @string

; Escapes.
(entity_reference) @escape
(numeric_character_reference) @escape
(backslash_escape) @escape
"##;

/// The inline half of markdown — emphasis, code spans, links — reached only
/// through the ranges the block tree marks inline ([`markdown_inline_ranges`]).
/// The crate's query plus strikethrough and `html_tag`, which it leaves
/// uncoloured.
static MARKDOWN_INLINE_HIGHLIGHTS_QUERY: LazyLock<String> = LazyLock::new(|| {
    format!(
        "{}\n{}",
        tree_sitter_md::HIGHLIGHT_QUERY_INLINE,
        r##"
; Not in the crate's query (nvim-treesitter leaves them to injections).
(strikethrough) @text.strike
(html_tag) @tag
"##
    )
});

/// Common Lisp highlights, rano's own (the grammar crate ships none). Only
/// predicates tree-sitter itself evaluates are used; the neovim-only ones
/// would be silently ignored, matching everything.
const DIFF_HIGHLIGHTS_QUERY: &str = r#"
(deletion) @diff.minus
(addition) @diff.plus
(location) @diff.hunk
[(old_file) (new_file) (command)] @diff.file
[(index) (mode) (similarity) (score)] @comment
(commit) @constant
(comment) @comment
"#;

const COMMONLISP_HIGHLIGHTS_QUERY: &str = r##"
; Plain symbols. `theme` has no "variable" entry, so the editor leaves them
; uncoloured; the more specific patterns below override this one.
(sym_lit) @variable

(comment) @comment
(block_comment) @comment
(dis_expr) @comment

(str_lit) @string
(format_specifier) @escape

(num_lit) @number
(array_dimension) @number
(char_lit) @constant
(nil_lit) @constant.builtin
(kwd_lit) @constant

; The `#` of `#:symbol` / `#:cl` is an anonymous token beside `kwd_lit`.
"#" @constant

((sym_lit) @constant
  (#any-of? @constant "t" "T" "nil" "NIL"))

; Earmuffed constants (+pi+) and special variables (*standard-output*).
; Character classes, not escaped stars: the query parser eats `\*`.
((sym_lit) @constant
  (#match? @constant "^[+][^+]+[+]$"))
((sym_lit) @variable.builtin
  (#match? @variable.builtin "^[*][^*]+[*]$"))

; Lambda-list markers (&rest, &key, ...).
((sym_lit) @attribute
  (#match? @attribute "^[&]"))

; Defining forms: the head keyword and the name being defined.
(defun_keyword) @keyword
(defun_header
  function_name: (_) @function)

; LOOP keywords.
[
  (accumulation_verb)
  (for_clause_word)
  "always" "and" "as" "do" "else" "finally" "for" "if" "initially"
  "into" "loop" "never" "repeat" "return" "unless" "until" "when"
  "while" "with"
] @keyword

; Reader macros — quote, quasiquote, unquote, function reference — and
; the #+/#- read conditionals, coloured like preprocessor lines.
(quoting_lit "'" @escape)
(syn_quoting_lit "`" @escape)
(unquoting_lit "," @escape)
(unquote_splicing_lit ",@" @escape)
(var_quoting_lit "#'" @escape)
["#+" "#-"] @preproc

["(" ")" "."] @punctuation.bracket

"=" @operator
(list_lit
  .
  (sym_lit) @operator
  (#match? @operator "^([+*<>=/-]|<=|>=|/=)$"))

; Call heads: a curated subset of the standard's functions, macros and
; special operators. The nvim-treesitter query generates the full lists;
; this covers the everyday ones, lowercase — the convention in Lisp
; source.
(list_lit
  .
  (sym_lit) @function
  (#any-of? @function
    "1+" "1-" "abort" "abs" "acons" "acosh" "adjoin" "alpha-char-p"
    "alphanumericp" "and" "append" "apply" "apropos" "apropos-list" "aref"
    "arrayp" "ash" "asin" "asinh" "assert" "assoc" "assoc-if"
    "assoc-if-not" "atan" "atanh" "atom" "block" "boundp" "break" "butlast"
    "byte" "car" "cadr" "caar" "cdar" "cddr" "caddr" "cdddr" "cadddr"
    "caadr" "cdadr" "cddar" "cdaar" "caaar" "cddddr" "case" "ccase"
    "ceiling" "cerror" "change-class" "char" "char-code" "char-downcase"
    "char-int" "char-name" "char-upcase" "characterp" "check-type" "cis"
    "class-name" "class-of" "clear-input" "clear-output" "close" "clrhash"
    "code-char" "coerce" "compile" "compile-file" "complement" "complex"
    "complexp" "concatenate" "cond" "conjugate" "cons" "consp" "constantly"
    "constantp" "continue" "copy-alist" "copy-list" "copy-seq"
    "copy-symbol" "copy-tree" "cos" "cosh" "count" "count-if"
    "count-if-not" "ctypecase" "decf" "declaim" "declare" "defclass"
    "defconstant" "defgeneric" "define-compiler-macro" "define-condition"
    "define-method-combination" "define-modify-macro"
    "define-setf-expander" "define-symbol-macro" "defmacro" "defmethod"
    "defpackage" "defparameter" "defsetf" "defstruct" "deftype" "defun"
    "defvar" "delete" "delete-duplicates" "delete-file" "delete-if"
    "delete-if-not" "delete-package" "denominator" "describe"
    "destructuring-bind" "digit-char" "digit-char-p" "directory" "do"
    "do*" "do-all-symbols" "do-external-symbols" "do-symbols" "dolist"
    "documentation" "dotimes" "dpb" "eighth" "elt" "endp" "eq" "eql"
    "equal" "equalp" "error" "etypecase" "eval" "eval-when" "evenp" "every"
    "expt" "exp" "export" "fboundp" "fceiling" "ffloor" "fifth" "fill"
    "find" "find-all-symbols" "find-class" "find-if" "find-if-not"
    "find-method" "find-package" "find-restart" "find-symbol"
    "finish-output" "first" "float" "floatp" "floor" "fmakunbound"
    "force-output" "format" "fourth" "fresh-line" "fround" "ftruncate"
    "funcall" "function" "functionp" "gcd" "gensym" "gentemp" "get" "getf"
    "gethash" "get-properties" "get-setf-expansion" "get-universal-time"
    "get-internal-real-time" "get-internal-run-time" "go" "graphic-char-p"
    "handler-bind" "handler-case" "hash-table-p" "identity" "if"
    "ignore-errors" "imagpart" "import" "in-package" "incf"
    "initialize-instance" "input-stream-p" "inspect" "integerp" "intern"
    "invoke-debugger" "invoke-restart" "invoke-restart-interactively"
    "isqrt" "keywordp" "labels" "lambda" "last" "lcm" "ldb" "ldiff"
    "length" "let" "let*" "list" "list*" "list-all-packages" "list-length"
    "listp" "load" "load-time-value" "locally" "log" "logand" "logandc1"
    "logandc2" "logbitp" "logcount" "logeqv" "logior" "lognand" "lognor"
    "lognot" "logorc1" "logorc2" "logtest" "logxor" "loop" "loop-finish"
    "lower-case-p" "macroexpand" "macroexpand-1" "macrolet" "make-array"
    "make-condition" "make-hash-table" "make-instance" "make-list"
    "make-package" "make-pathname" "make-string" "make-string-input-stream"
    "make-string-output-stream" "make-symbol" "makunbound" "map" "mapc"
    "mapcan" "mapcar" "mapcon" "maphash" "map-into" "maplist" "max"
    "member" "member-if" "member-if-not" "merge" "merge-pathnames" "min"
    "minusp" "mismatch" "mod" "muffle-warning" "multiple-value-bind"
    "multiple-value-call" "multiple-value-list" "multiple-value-prog1"
    "multiple-value-setq" "nbutlast" "nconc" "next-method-p"
    "call-next-method" "nintersection" "ninth" "not" "notany" "notevery"
    "nreconc" "nreverse" "nset-difference" "nset-exclusive-or" "nsublis"
    "nsubst" "nsubstitute" "nsubstitute-if" "nsubstitute-if-not" "nth"
    "nthcdr" "nth-value" "null" "numberp" "numerator" "nunion" "oddp"
    "open" "or" "package-name" "packagep" "pairlis" "parse-integer"
    "parse-namestring" "pathname" "pathnamep" "peek-char" "phase" "plusp"
    "pop" "position" "position-if" "position-if-not" "prin1"
    "prin1-to-string" "princ" "princ-to-string" "print" "probe-file"
    "proclaim" "prog" "prog*" "prog1" "prog2" "progn" "progv" "provide"
    "psetf" "psetq" "push" "pushnew" "quote" "random" "rassoc" "rassoc-if"
    "rassoc-if-not" "rational" "rationalize" "rationalp" "read"
    "read-byte" "read-char" "read-char-no-hang" "read-delimited-list"
    "read-from-string" "read-line" "read-preserving-whitespace"
    "read-sequence" "realpart" "reduce" "reinitialize-instance" "rem"
    "remf" "remhash" "remove" "remove-duplicates" "remove-if"
    "remove-if-not" "remprop" "rename-file" "replace" "require" "rest"
    "restart-bind" "restart-case" "restart-name" "revappend" "reverse"
    "room" "rotatef" "round" "rplaca" "rplacd" "schar" "search" "second"
    "set" "set-difference" "set-exclusive-or" "setf" "setq" "seventh"
    "shadow" "shared-initialize" "shiftf" "signum" "signal" "sin" "sinh"
    "sixth" "sleep" "slot-boundp" "slot-exists-p" "slot-makunbound"
    "slot-value" "some" "sort" "special-operator-p" "sqrt" "stable-sort"
    "step" "store-value" "string" "string-capitalize" "string-downcase"
    "stringp" "string-left-trim" "string-right-trim" "string-trim"
    "string-upcase" "streamp" "sublis" "subseq" "subsetp" "subst"
    "substitute" "substitute-if" "substitute-if-not" "subtypep" "svref"
    "sxhash" "symbol-function" "symbol-macrolet" "symbol-name"
    "symbol-package" "symbol-plist" "symbol-value" "symbolp" "tagbody"
    "tan" "tanh" "tenth" "terpri" "the" "third" "throw" "time" "trace"
    "tree-equal" "truename" "truncate" "typecase" "type-of" "typep"
    "unexport" "unintern" "union" "unless" "unread-char" "unuse-package"
    "untrace" "unwind-protect" "upper-case-p" "use-package" "use-value"
    "values" "values-list" "vector" "vectorp" "vector-pop" "vector-push"
    "vector-push-extend" "warn" "wild-pathname-p" "with-accessors"
    "with-compilation-unit" "with-condition-restarts"
    "with-hash-table-iterator" "with-input-from-string" "with-open-file"
    "with-open-stream" "with-output-to-string" "with-package-iterator"
    "with-simple-restart" "with-slots" "with-standard-io-syntax" "write"
    "write-byte" "write-char" "write-line" "write-sequence"
    "write-string" "write-to-string" "yes-or-no-p" "y-or-n-p" "zerop"))
"##;

/// Map a file to its language: by name, then extension, then contents
/// ([`detect_sample`]). The one-liner for a caller with only line one.
pub fn detect(name: Option<&Path>, first_line: Option<&str>) -> Option<Lang> {
    detect_sample(name, first_line.unwrap_or(""))
}

/// Lines of a file the content probe reads: enough for a shebang, a diff
/// header or a `key = value` shape, and still cheap on the refresh path.
pub const SAMPLE_LINES: usize = 12;

/// Bytes of those lines the probe reads at most; a buffer can hold megabyte rows.
pub const SAMPLE_BYTES: usize = 2048;

/// Map a file to its language: by name, then extension, then — only then —
/// contents; a name is a statement, contents are evidence.
pub fn detect_sample(name: Option<&Path>, sample: &str) -> Option<Lang> {
    // The whole name first: `tmux.conf` is shell where `.conf` alone is not.
    // The columnar databases live here because `fstab` is the name.
    if let Some(fmt) = name.and_then(columns::detect_format) {
        return Some(Lang::Columns(fmt));
    }
    if let Some(l) = detect_filename(name) {
        return Some(l);
    }
    if let Some(l) = name
        .and_then(|p| p.file_name())
        .and_then(|f| f.to_str())
        .and_then(linguist::by_filename)
    {
        return Some(l);
    }
    // The longest known suffix before the hand-written table: linguist knows
    // multi-part extensions (`emacs.desktop`) the table does not.
    if let Some(l) = name
        .and_then(|p| p.file_name())
        .and_then(|f| f.to_str())
        .and_then(linguist::by_suffix)
    {
        return Some(l);
    }
    // The hand-written extensions, for what linguist does not list for our languages —
    // `.conf` above all, which its INI does not carry because it is ambiguous elsewhere.
    if let Some(ext) = name.and_then(|n| n.extension()).and_then(|e| e.to_str()) {
        match ext.to_ascii_lowercase().as_str() {
            "rs" => return Some(Lang::Rust),
            "go" => return Some(Lang::Go),
            "sh" | "bash" => return Some(Lang::Bash),
            "py" | "pyw" => return Some(Lang::Python),
            "c" | "h" => return Some(Lang::C),
            "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => return Some(Lang::Cpp),
            "proto" => return Some(Lang::Protobuf),
            "json" => return Some(Lang::Json),
            // .asd is an ASDF system definition, also Common Lisp.
            "lisp" | "cl" | "lsp" | "asd" => return Some(Lang::CommonLisp),
            "js" | "jsx" | "mjs" | "cjs" => return Some(Lang::JavaScript),
            "ts" | "mts" | "cts" => return Some(Lang::TypeScript),
            "tsx" => return Some(Lang::Tsx),
            "md" | "markdown" => return Some(Lang::Markdown),
            "toml" => return Some(Lang::Toml),
            "yaml" | "yml" => return Some(Lang::Yaml),
            "html" | "htm" | "xhtml" => return Some(Lang::Html),
            "xml" | "xsd" | "xsl" | "xslt" => return Some(Lang::Xml),
            "css" => return Some(Lang::Css),
            "lua" => return Some(Lang::Lua),
            "rb" | "rake" => return Some(Lang::Ruby),
            "php" | "phtml" => return Some(Lang::Php),
            "java" => return Some(Lang::Java),
            "jl" => return Some(Lang::Julia),
            "mk" => return Some(Lang::Make),
            "cmake" => return Some(Lang::Cmake),
            "dockerfile" => return Some(Lang::Dockerfile),
            // `.conf` is ours (ambiguous elsewhere — nginx shares it); the
            // systemd/XDG set is linguist's INI list.
            "ini" | "cfg" | "conf" | "properties" | "cnf" | "service" | "socket" | "timer"
            | "mount" | "automount" | "target" | "slice" | "path" | "swap" | "scope"
            | "desktop" | "directory" | "container" | "network" | "url" => {
                return Some(Lang::Ini);
            }
            "diff" | "patch" => return Some(Lang::Diff),
            "el" => return Some(Lang::Elisp),
            "erl" | "hrl" => return Some(Lang::Erlang),
            "scm" | "ss" => return Some(Lang::Scheme),
            "sql" => return Some(Lang::Sql),
            "clj" | "cljs" | "cljc" | "edn" => return Some(Lang::Clojure),
            "aql" => return Some(Lang::Aql),
            "cs" => return Some(Lang::CSharp),
            "swift" => return Some(Lang::Swift),
            "scala" | "sc" => return Some(Lang::Scala),
            "ps1" | "psm1" | "psd1" => return Some(Lang::PowerShell),
            "ex" | "exs" => return Some(Lang::Elixir),
            "kt" | "kts" => return Some(Lang::Kotlin),
            "hs" => return Some(Lang::Haskell),
            "hcl" | "tf" | "tfvars" => return Some(Lang::Hcl),
            "nix" => return Some(Lang::Nix),
            "sol" => return Some(Lang::Solidity),
            "zig" => return Some(Lang::Zig),
            "r" => return Some(Lang::R),
            "dart" => return Some(Lang::Dart),
            "ml" | "mli" => return Some(Lang::Ocaml),
            "m" | "mm" => return Some(Lang::Objc),
            "graphql" | "gql" => return Some(Lang::Graphql),
            // Linguist files `.scad` under OpenSCAD; the generated table only
            // carries the languages it was written for, so this one is ours.
            "scad" => return Some(Lang::OpenScad),
            _ => {}
        }
        // The long tail of extensions comes from linguist; the match above
        // keeps only the ones with a reason worth writing down.
    }
    detect_content(sample)
}

/// The last resort: a file's first lines, when its name said nothing. `#!`
/// must be line one. A columnar file gets no language — no grammar here
/// describes it, and colouring one would be a confident lie.
fn detect_content(sample: &str) -> Option<Lang> {
    // 1. A shebang, on line one and nowhere else.
    if let Some(first) = sample.split('\n').next()
        && let Some(lang) = detect_shebang(first)
    {
        return Some(lang);
    }
    let mut after_minus = false;
    let mut ini = false;
    let mut section = false;
    let mut assignment = false;
    for line in sample.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with(';') {
            continue;
        }
        // 2. A unified diff: `--- a/x`, then `+++ b/x`, in that order.
        if t.starts_with("--- ") && t.len() > 4 {
            after_minus = true;
            continue;
        }
        if after_minus && t.starts_with("+++ ") && t.len() > 4 {
            return Some(Lang::Diff);
        }
        // 3. A section header.
        if t.len() > 2 && t.starts_with('[') && t.ends_with(']') {
            section = true;
            continue;
        }
        // 4. An assignment: ini spaces the `=`, shell does not, and a shell
        // value is one word — which keeps `fstab`'s `UUID=… /boot vfat …` out.
        let Some(eq) = t.find('=') else { continue };
        let (key, value) = (&t[..eq], t[eq + 1..].trim());
        if value.is_empty() {
            continue;
        }
        if key.ends_with([' ', '\t']) {
            ini = true;
            continue;
        }
        let ident = !key.is_empty()
            && key.chars().enumerate().all(|(i, c)| {
                if i == 0 {
                    c.is_ascii_alphabetic() || c == '_'
                } else {
                    c.is_ascii_alphanumeric() || c == '_'
                }
            });
        let quoted = value.len() >= 2
            && ((value.starts_with('"') && value.ends_with('"'))
                || (value.starts_with('\'') && value.ends_with('\'')));
        if ident && (quoted || !value.contains(char::is_whitespace)) {
            assignment = true;
        }
    }
    // A section is the stronger signal: a unit file has both `[Unit]` and
    // `Environment="X=1"`, and it is an ini file.
    if ini || section {
        return Some(Lang::Ini);
    }
    if assignment {
        return Some(Lang::Bash);
    }
    None
}

/// The language the ladder gives this buffer: what is this, as the highlighter sees it.
pub fn language_of(buf: &Buffer) -> Option<Lang> {
    detect_sample(buf.name.as_deref(), &sample_of(buf))
}

/// The first [`SAMPLE_LINES`] lines of `buf`, at most [`SAMPLE_BYTES`], for [`detect_sample`].
fn sample_of(buf: &Buffer) -> String {
    let mut out = String::new();
    for r in 0..buf.row_count().min(SAMPLE_LINES) {
        let Some(row) = buf.row_opt(r) else { break };
        // Room for this row and the newline that ends it: a megabyte row must not push
        // the sample past its cap.
        let room = SAMPLE_BYTES.saturating_sub(out.len() + 1);
        out.extend(row.iter().take(room));
        out.push('\n');
        if out.len() >= SAMPLE_BYTES {
            break;
        }
    }
    out
}

/// A language's highlight query, compiled once per process: `Query::new`
/// builds its automata and is far too costly to repeat per call. `None` is
/// cached too, so a query that fails to compile is not retried each time.
fn highlight_query(lang: Lang) -> Option<Arc<Query>> {
    static CACHE: OnceLock<Mutex<HashMap<Lang, Option<Arc<Query>>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(q) = guard.get(&lang) {
        return q.clone();
    }
    let compiled = Query::new(&lang.language(), lang.query())
        .ok()
        .map(Arc::new);
    guard.insert(lang, compiled.clone());
    compiled
}

/// Files known by NAME, not extension: `Makefile`, `Dockerfile`, the ini
/// dotfiles. Case-insensitive.
fn detect_filename(name: Option<&Path>) -> Option<Lang> {
    let file = name?.file_name()?.to_str()?.to_ascii_lowercase();
    if file == "makefile" || file == "gnumakefile" || file.starts_with("makefile.") {
        return Some(Lang::Make);
    }
    if file == "dockerfile" || file.starts_with("dockerfile.") {
        return Some(Lang::Dockerfile);
    }
    if file == "cmakelists.txt" {
        return Some(Lang::Cmake);
    }
    if matches!(
        file.as_str(),
        ".editorconfig" | ".gitconfig" | ".gitmodules"
    ) {
        return Some(Lang::Ini);
    }
    None
}

/// Language for a `#!` first line. Handles `#!/bin/sh`, `#! /bin/sh` and
/// `#!/usr/bin/env [-S …] python3` forms; interpreters we have no grammar
/// for (perl, awk, …) map to None.
fn detect_shebang(line: &str) -> Option<Lang> {
    let rest = line.strip_prefix("#!")?.trim_start();
    let mut words = rest.split_whitespace();
    let mut interp = words.next()?.rsplit('/').next()?;
    if interp == "env" {
        interp = words.find(|w| !w.starts_with('-'))?.rsplit('/').next()?;
    }
    match interp {
        "sh" | "bash" | "dash" | "ash" | "zsh" | "ksh" => Some(Lang::Bash),
        "python" | "python2" | "python3" | "pypy" | "pypy3" => Some(Lang::Python),
        // Common Lisp scripts, usually `#!/usr/bin/sbcl --script`.
        "sbcl" | "ccl" | "clisp" | "ecl" | "abcl" | "gcl" => Some(Lang::CommonLisp),
        "node" | "nodejs" => Some(Lang::JavaScript),
        "ruby" | "rake" => Some(Lang::Ruby),
        "php" => Some(Lang::Php),
        // Version-suffixed Lua interpreters: lua, lua5.4, luajit, …
        w if w.starts_with("lua") => Some(Lang::Lua),
        // And the long tail, from linguist: `ts-node`, `bun`, `deno`, `sbcl`, …
        other => linguist::by_interpreter(other),
    }
}

// Deliberately no size threshold between whole-document and windowed
// highlighting: the window covers a small buffer whole anyway, so the full
// path never wins. Diagnostics come from their own debounced parse.

/// A char window into a buffer: which rows, and — for the first and last row
/// only — which columns. `cols` is what bounds the single megabyte row
/// (minified JSON) that `rows` alone would swallow whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    /// Buffer rows covered, inclusive.
    pub rows: (usize, usize),
    /// `(start, end)` char columns, applied to the first and last row
    /// respectively. Ignored for a single row where start >= end.
    pub cols: (usize, usize),
}

impl Window {
    /// A window over whole rows.
    pub fn rows(first: usize, last: usize) -> Self {
        Self {
            rows: (first, last),
            cols: (0, usize::MAX),
        }
    }

    /// A window over one row's `[from, to)` char columns.
    pub fn cols(row: usize, from: usize, to: usize) -> Self {
        Self {
            rows: (row, row),
            cols: (from, to),
        }
    }

    /// The char range of `row` this window covers, as `(from, to)`.
    pub fn cols_of(&self, row: usize) -> (usize, usize) {
        let from = if row == self.rows.0 { self.cols.0 } else { 0 };
        let to = if row == self.rows.1 {
            self.cols.1
        } else {
            usize::MAX
        };
        (from, to)
    }

    /// How many characters the window can cover, for a buffer whose rows are
    /// `len_of`. Bounded by the buffer, not by the request.
    pub fn char_count(&self, n_rows: usize, len_of: impl Fn(usize) -> usize) -> usize {
        let last = self.rows.1.min(n_rows.saturating_sub(1));
        let mut total = 0usize;
        for row in self.rows.0..=last {
            let (from, to) = self.cols_of(row);
            let len = len_of(row);
            let from = from.min(len);
            let to = to.min(len).max(from);
            total += to - from + 1; // +1 for the newline joining rows
        }
        total
    }
}

/// The window's text, and the `(row, col)` offset of its first character,
/// added back by [`Highlighter::style_at`]. Each covered row ends with a
/// newline, so a partial first row still reads as a line to the grammar.
/// What one line of a file mid-merge is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    /// Outside any conflict: every version has it.
    Text,
    /// `<<<<<<<`, `|||||||`, `=======` or `>>>>>>>`.
    Marker,
    Ours,
    Base,
    Theirs,
}

/// Every line of `src` classified; empty when there is no conflict. The base
/// and theirs sections count only inside one, so markdown's setext underline
/// is left alone; a conflict still open at the end keeps its lines.
fn conflict_parts(src: &str) -> Vec<Part> {
    if !src.contains("<<<<<<<") {
        return Vec::new();
    }
    let marker = |l: &str, c: &str| {
        l.strip_prefix(c)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
    };
    let mut state = Part::Text;
    src.split('\n')
        .map(|l| {
            let l = l.strip_suffix('\r').unwrap_or(l);
            let (part, next) = match state {
                _ if marker(l, "<<<<<<<") && state == Part::Text => (Part::Marker, Part::Ours),
                Part::Ours if marker(l, "|||||||") => (Part::Marker, Part::Base),
                Part::Ours | Part::Base if l == "=======" => (Part::Marker, Part::Theirs),
                Part::Theirs if marker(l, ">>>>>>>") => (Part::Marker, Part::Text),
                s => (s, s),
            };
            state = next;
            part
        })
        .collect()
}

/// The marker lines' indexes.
#[cfg(test)]
fn conflict_marker_lines(src: &str) -> Vec<usize> {
    conflict_parts(src)
        .iter()
        .enumerate()
        .filter(|(_, p)| **p == Part::Marker)
        .map(|(i, _)| i)
        .collect()
}

fn conflict_regions(parts: &[Part]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, p) in parts.iter().enumerate() {
        match (p, start) {
            (Part::Marker, None) => start = Some(i),
            (Part::Text, Some(s)) => {
                out.push((s, i - 1));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push((s, parts.len().saturating_sub(1)));
    }
    out
}

fn version(src: &str, parts: &[Part], side: Part) -> String {
    if parts.is_empty() {
        return src.to_string();
    }
    src.split('\n')
        .zip(parts.iter().chain(std::iter::repeat(&Part::Text)))
        .map(|(l, p)| {
            if *p == Part::Text || *p == side {
                l.to_string()
            } else {
                l.chars()
                    .map(|c| if c.is_ascii() && c != '\r' { ' ' } else { c })
                    .collect()
            }
        })
        .collect::<Vec<String>>()
        .join("\n")
}

fn conflict_marker_style() -> Style {
    Style::of(Role::Faint)
}

fn conflict_tint(p: Part) -> Option<Role> {
    match p {
        Part::Ours => Some(Role::Removed),
        Part::Theirs => Some(Role::Added),
        Part::Base => Some(Role::Faint),
        Part::Text | Part::Marker => None,
    }
}

fn window_text(buf: &Buffer, win: Window) -> (String, usize, usize) {
    let last = win.rows.1.min(buf.row_count().saturating_sub(1));
    let first = win.rows.0.min(last);
    let mut s = String::with_capacity(win.char_count(buf.row_count(), |r| buf.row(r).len()) * 4);
    for row in first..=last {
        let (from, to) = win.cols_of(row);
        let line = buf.row(row);
        let from = from.min(line.len());
        let to = to.min(line.len()).max(from);
        s.extend(line[from..to].iter());
        s.push('\n');
    }
    let base_col = win.cols_of(first).0.min(buf.row(first).len());
    (s, first, base_col)
}

fn line_char_counts(src: &str) -> Vec<usize> {
    src.split('\n').map(|l| l.chars().count()).collect()
}

fn char_col(src: &str, lo: usize, b: usize, ascii: bool) -> usize {
    if ascii {
        b - lo
    } else {
        src[lo..b].chars().count()
    }
}

fn markdown_inline_node_ranges(tree: &Tree) -> Vec<Vec<(usize, usize)>> {
    let mut out = Vec::new();
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        if node.kind() == "inline" || node.kind() == "pipe_table_cell" {
            let mut ranges = Vec::new();
            let mut at = node.start_byte();
            let mut cursor = node.walk();
            for child in node.children(&mut cursor).filter(|c| c.is_named()) {
                if child.start_byte() > at {
                    ranges.push((at, child.start_byte()));
                }
                at = at.max(child.end_byte());
            }
            if at < node.end_byte() {
                ranges.push((at, node.end_byte()));
            }
            if !ranges.is_empty() {
                out.push(ranges);
            }
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    // Document order: the captures of an earlier node are applied first; a stable order keeps the result reproducible.
    out.sort_unstable();
    out
}

#[cfg(test)]
fn markdown_inline_ranges(tree: &Tree) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = markdown_inline_node_ranges(tree).concat();
    out.sort_unstable();
    out
}

fn theme(name: &str) -> Style {
    let role = match name {
        "boolean" | "float" | "field" => Role::NumberLit,
        "module" | "namespace" => Role::TypeName,
        // An attribute is a directive to the compiler, as `preproc` is.
        "attribute" | "conditional" | "repeat" | "exception" | "storageclass" | "media"
        | "supports" | "keyframes" | "charset" | "import" | "tag" => Role::Keyword,
        "operator" | "punctuation" => Role::Punctuation,
        "method" => Role::FuncName,
        "error" => Role::Failure,
        "text.literal" => Role::Code,
        "text.emphasis" => return Style::new().italic(),
        "text.strong" => Role::Strong,
        "text.uri" | "text.reference" => Role::Link,
        "text.strike" => Role::Faint,
        _ => match crate::highlight::role_for_capture(name) {
            // A dotted name neither table matched falls back to its prefix.
            Role::Plain => {
                return match name.split_once('.') {
                    Some((prefix, _)) => theme(prefix),
                    None => Style::new(),
                };
            }
            r => r,
        },
    };
    Style::of(role)
}

pub struct Highlighter {
    parser: Parser,
    inline_parser: Parser,
    line_styles: Vec<Vec<Style>>,
    window: Option<(Window, usize, usize)>,
    window_covers_whole: bool,
    tree: Option<Tree>,
    diag_tree: Option<Tree>,
    diag_conflicts: Vec<(usize, usize)>,
    pub parses: u64,
    pub mode: Mode,
}

impl Highlighter {
    pub fn new() -> Self {
        Self {
            parser: Parser::new(),
            inline_parser: Parser::new(),
            line_styles: Vec::new(),
            window: None,
            window_covers_whole: false,
            tree: None,
            diag_tree: None,
            diag_conflicts: Vec::new(),
            parses: 0,
            mode: Mode::Detected,
        }
    }

    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
    }

    pub fn refresh(&mut self, buf: &Buffer) {
        self.refresh_rows(buf, None);
    }

    pub fn refresh_window(&mut self, buf: &Buffer, win: Window) {
        let last = win.rows.1.min(buf.row_count().saturating_sub(1));
        if win.rows.0 > last {
            return;
        }
        self.refresh_rows(buf, Some(win));
    }

    pub fn styled_window(&self) -> Option<Window> {
        self.window.map(|(w, _, _)| w)
    }

    fn refresh_rows(&mut self, buf: &Buffer, win: Option<Window>) {
        let sample = sample_of(buf);
        // Who decides: the user if they said, the ladder otherwise; a chosen language is used as is.
        let lang = match self.mode {
            Mode::Lang(l) => Some(l),
            Mode::Plain => None,
            // A binary is not text; a chosen mode still wins.
            Mode::Detected if buf.binary => None,
            Mode::Detected => detect_sample(buf.name.as_deref(), &sample),
        };
        let Some(lang) = lang else {
            self.clear();
            return;
        };
        // A refresh count rather than a clock: "no parse on an idle frame"
        self.parses += 1;

        // Only the window's characters are materialised; `buf.text()` copies the whole document.
        let (source, base_row, base_col) = match win {
            None => (buf.text(), 0usize, 0usize),
            Some(w) => {
                let (text, base_row, base_col) = window_text(buf, w);
                (text, base_row, base_col)
            }
        };
        // Mid-merge, the text is coloured as ours' version of the file; the markers are bands.
        let parts = conflict_parts(&source);
        let full = source;
        let source = version(&full, &parts, Part::Ours);
        // What was actually parsed, after the buffer's own bounds clamped it.
        let parsed = win.map(|w| Window {
            rows: (w.rows.0, w.rows.1.min(buf.row_count().saturating_sub(1))),
            cols: w.cols,
        });
        // A language with no grammar builds its grid from the text and stops here, before the parse.
        if let Lang::Columns(fmt) = lang {
            self.line_styles = columns::grid(&source, fmt);
            self.window = parsed.map(|w| (w, base_row, base_col));
            self.window_covers_whole = match parsed {
                Some(w) => w.rows.0 == 0 && w.rows.1 + 1 >= buf.row_count(),
                None => false,
            };
            return;
        }
        if self.parser.set_language(&lang.language()).is_err() {
            self.clear();
            return;
        }

        // Always a fresh parse: reusing the previous tree leaks stale byte offsets and panics in tree-sitter.
        let Some(tree) = self.parser.parse(source.as_bytes(), None) else {
            self.clear();
            return;
        };
        self.tree = Some(tree);

        // Process-wide, not per instance — see [`highlight_query`].
        let Some(query) = highlight_query(lang) else {
            self.clear();
            return;
        };

        let tree = self.tree.as_ref().unwrap();
        let mut grid = Self::build_styles(&source, tree, &query);
        // Markdown is two grammars: the block pass coloured structure, the inline pass emphasis and links.
        if lang == Lang::Markdown {
            let block = self.tree.clone().expect("just set");
            self.markdown_inline_pass(&source, &block, |slice, base_row, t, q| {
                Self::apply_styles(slice, t, q, base_row, &mut grid)
            });
        }
        for side in [Part::Base, Part::Theirs] {
            if !parts.contains(&side) {
                continue;
            }
            let src = version(&full, &parts, side);
            let Some(tree) = self.parser.parse(src.as_bytes(), None) else {
                continue;
            };
            let other = Self::build_styles(&src, &tree, &query);
            for (i, p) in parts.iter().enumerate() {
                if *p == side
                    && let (Some(row), Some(theirs)) = (grid.get_mut(i), other.get(i))
                {
                    row.clone_from(theirs);
                }
            }
        }
        for (i, p) in parts.iter().enumerate() {
            let Some(row) = grid.get_mut(i) else { continue };
            if *p == Part::Marker {
                row.fill(conflict_marker_style());
            } else if let Some(tint) = conflict_tint(*p) {
                // The tint under the syntax role, so the code keeps its colours.
                let under = Style::of(tint);
                for cell in row.iter_mut() {
                    *cell = under.patch(cell);
                }
            }
        }
        self.line_styles = grid;
        self.window = parsed.map(|w| (w, base_row, base_col));
        // A window covering every row is the whole document, so its tree is complete.
        self.window_covers_whole = match parsed {
            Some(w) => w.rows.0 == 0 && w.rows.1 + 1 >= buf.row_count(),
            None => false,
        };
    }

    fn clear(&mut self) {
        self.line_styles.clear();
        self.tree = None;
        self.window = None;
        self.window_covers_whole = false;
    }

    fn markdown_inline_pass<F: FnMut(&str, usize, &Tree, &Query)>(
        &mut self,
        src: &str,
        block: &Tree,
        mut apply: F,
    ) {
        let Some(query) = highlight_query(Lang::MarkdownInline) else {
            return;
        };
        if self
            .inline_parser
            .set_language(&Lang::MarkdownInline.language())
            .is_err()
        {
            return;
        }
        // Line starts computed once: recomputing them per node made this quadratic.
        let mut line_starts = vec![0usize];
        for (i, b) in src.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i + 1);
            }
        }
        let row_of = |byte: usize| {
            line_starts
                .partition_point(|&o| o <= byte)
                .saturating_sub(1)
        };

        for group in markdown_inline_node_ranges(block) {
            // Only the node's own bytes reach the parser; the slice is grown to whole rows.
            let lo = group[0].0;
            let hi = group[group.len() - 1].1;
            let base_row = row_of(lo);
            let slice_lo = line_starts[base_row];
            let slice_hi = line_starts
                .get(row_of(hi.saturating_sub(1)) + 1)
                .copied()
                .unwrap_or(src.len())
                .max(hi);
            let slice = &src[slice_lo..slice_hi];
            let ranges: Vec<Range> = group
                .iter()
                .map(|&(s, e)| Range {
                    start_byte: s.saturating_sub(slice_lo),
                    end_byte: e.saturating_sub(slice_lo).min(slice.len()),
                    start_point: point_of(slice, s.saturating_sub(slice_lo)).into(),
                    end_point: point_of(slice, e.saturating_sub(slice_lo).min(slice.len())).into(),
                })
                .collect();
            if self.inline_parser.set_included_ranges(&ranges).is_err() {
                continue;
            }
            if let Some(tree) = self.inline_parser.parse(slice.as_bytes(), None) {
                apply(slice, base_row, &tree, &query);
            }
        }
    }

    pub fn parse_for_diagnostics(&mut self, buf: &Buffer) -> bool {
        let sample = sample_of(buf);
        let lang = match self.mode {
            Mode::Lang(l) => Some(l),
            Mode::Plain => None,
            // A binary is not text; a chosen mode still wins.
            Mode::Detected if buf.binary => None,
            Mode::Detected => detect_sample(buf.name.as_deref(), &sample),
        };
        let Some(lang) = lang else {
            self.diag_tree = None;
            return false;
        };
        // No grammar, so no tree: nothing to report from.
        if matches!(lang, Lang::Columns(_)) {
            self.diag_tree = None;
            return false;
        }
        if self.parser.set_language(&lang.language()).is_err() {
            self.diag_tree = None;
            return false;
        }
        // The parser's bytes are the file's own when the file IS the document: `text` and the
        // `version` below would rebuild 30 MB of characters and copy the result, to hand over
        // what is already a byte string on disk. `conflict_parts` answers "no conflict" for a
        // source with no marker in it, so the same test on the bytes lets them through as they
        // are; anything with a marker takes the character path, exactly as it did.
        let (source, conflicts) = match buf.pristine_bytes() {
            Some(bytes) if memchr::memmem::find(&bytes, b"<<<<<<<").is_none() => {
                (bytes, Vec::new())
            }
            _ => {
                let text = buf.text();
                // Mid-merge, ours' version of the file is what is checked.
                let parts = conflict_parts(&text);
                let ours = version(&text, &parts, Part::Ours);
                (ours.into_bytes(), conflict_regions(&parts))
            }
        };
        self.diag_conflicts = conflicts;
        match self.parser.parse(source.as_slice(), None) {
            Some(tree) => {
                self.diag_tree = Some(tree);
                true
            }
            None => {
                self.diag_tree = None;
                false
            }
        }
    }

    pub fn style_at(&self, p: Pos) -> Option<Style> {
        // A windowed grid is indexed from the window's first character; outside it there is no answer.
        let (row_idx, col_idx) = match self.window {
            Some((_, base_row, base_col)) => {
                let row = p.row.checked_sub(base_row)?;
                let col = if row == 0 {
                    p.col.checked_sub(base_col)?
                } else {
                    p.col
                };
                (row, col)
            }
            None => (p.row, p.col),
        };
        let row = self.line_styles.get(row_idx)?;
        let st = row.get(col_idx)?;
        if *st == Style::new() {
            None
        } else {
            Some(st.clone())
        }
    }

    pub fn classes(&mut self, src: &str, lang: Lang) -> Vec<Vec<Option<String>>> {
        let Some(tree) = (|| {
            self.parser.set_language(&lang.language()).ok()?;
            self.parser.parse(src.as_bytes(), None)
        })() else {
            return Vec::new();
        };
        // Shared process-wide, not per instance — see [`highlight_query`].
        let Some(query) = highlight_query(lang) else {
            return Vec::new();
        };
        self.tree = Some(tree);
        let mut grid = Self::build_classes(src, self.tree.as_ref().unwrap(), &query);
        // The same two-grammar split as `refresh`.
        if lang == Lang::Markdown {
            let block = self.tree.clone().expect("just set");
            self.markdown_inline_pass(src, &block, |slice, base_row, t, q| {
                Self::apply_classes(slice, t, q, base_row, &mut grid)
            });
        }
        grid
    }

    pub fn syntax_errors(&self, lines: &[Vec<char>]) -> Vec<(usize, usize, usize, String)> {
        // The diagnostics tree, not the colour tree; `None` until the first debounced parse.
        let Some(tree) = self.diag_tree.as_ref() else {
            return Vec::new();
        };
        // One diagnostic per conflict, on its `<<<<<<<` line.
        let mut out: Vec<(usize, usize, usize, String)> = self
            .diag_conflicts
            .iter()
            .map(|&(s, _)| {
                (
                    s,
                    0,
                    7,
                    "merge conflict (M-p shows it side by side)".to_string(),
                )
            })
            .collect();
        let root = tree.root_node();
        if !root.has_error() {
            return out;
        }
        let first_own = out.len();
        let mut stack = vec![(root, false)];
        while let Some((node, in_error)) = stack.pop() {
            let is_error = node.is_error() && !in_error;
            if node.is_missing() {
                // Missing nodes are zero-width insertion points; the caller widens them.
                let (l, c) = char_pos(lines, node.start_position());
                out.push((l, c, c, format!("missing {}", node.kind())));
                continue;
            }
            if is_error {
                let (l, c) = char_pos(lines, node.start_position());
                let (el, ec) = char_pos(lines, node.end_position());
                let end = if el == l { ec } else { c + 1 };
                out.push((l, c, end.max(c + 1), "syntax error".to_string()));
            }
            let mut cursor = node.walk();
            if cursor.goto_first_child() {
                loop {
                    stack.push((cursor.node(), in_error || is_error));
                    if !cursor.goto_next_sibling() {
                        break;
                    }
                }
            }
        }
        // Errors inside a conflict are the sides read one after another.
        let conflicts = &self.diag_conflicts;
        let mut i = first_own;
        while i < out.len() {
            if conflicts.iter().any(|&(s, e)| (s..=e).contains(&out[i].0)) {
                out.swap_remove(i);
            } else {
                i += 1;
            }
        }
        out.sort();
        out.dedup();
        out
    }

    fn build_styles(src: &str, tree: &Tree, query: &Query) -> Vec<Vec<Style>> {
        let mut line_styles: Vec<Vec<Style>> = line_char_counts(src)
            .into_iter()
            .map(|n| vec![Style::new(); n])
            .collect();
        Self::apply_styles(src, tree, query, 0, &mut line_styles);
        line_styles
    }

    fn apply_styles(
        src: &str,
        tree: &Tree,
        query: &Query,
        row_base: usize,
        line_styles: &mut [Vec<Style>],
    ) {
        Self::for_each_capture(src, tree, query, row_base, |r, cs, name| {
            let style = theme(name);
            if style == Style::new() {
                return;
            }
            for cell in &mut line_styles[r][cs] {
                cell.clone_from(&style);
            }
        });
    }

    fn build_classes(src: &str, tree: &Tree, query: &Query) -> Vec<Vec<Option<String>>> {
        let mut grid: Vec<Vec<Option<String>>> = line_char_counts(src)
            .into_iter()
            .map(|n| vec![None; n])
            .collect();
        Self::apply_classes(src, tree, query, 0, &mut grid);
        grid
    }

    fn apply_classes(
        src: &str,
        tree: &Tree,
        query: &Query,
        row_base: usize,
        grid: &mut [Vec<Option<String>>],
    ) {
        Self::for_each_capture(src, tree, query, row_base, |r, cs, name| {
            for cell in &mut grid[r][cs] {
                *cell = Some(name.to_string());
            }
        });
    }

    fn for_each_capture(
        src: &str,
        tree: &Tree,
        query: &Query,
        row_base: usize,
        mut f: impl FnMut(usize, std::ops::Range<usize>, &str),
    ) {
        // Byte ranges of each line — `split('\n')`'s pieces exactly.
        let mut bounds: Vec<(usize, usize)> = Vec::new();
        let mut start = 0usize;
        for (i, b) in src.bytes().enumerate() {
            if b == b'\n' {
                bounds.push((start, i));
                start = i + 1;
            }
        }
        bounds.push((start, src.len()));
        let starts: Vec<usize> = bounds.iter().map(|(s, _)| *s).collect();
        // An ASCII line converts byte offset to char index by subtraction.
        let ascii: Vec<bool> = bounds.iter().map(|(s, e)| src[*s..*e].is_ascii()).collect();

        let names = query.capture_names();
        let mut cursor = QueryCursor::new();
        let mut caps = cursor.captures(query, tree.root_node(), src.as_bytes());
        // A row cursor that only ever moves forward: captures arrive in document order.
        let mut row = 0usize;
        while let Some((m, i)) = caps.next() {
            let cap = m.captures()[*i];
            let name = names.get(cap.index as usize).copied().unwrap_or("");
            let (s, e) = (cap.node.start_byte(), cap.node.end_byte());
            if starts[row] > s {
                // A capture before its predecessor: a binary search, because correctness beats speed here.
                row = starts.partition_point(|&o| o <= s).saturating_sub(1);
            } else {
                while row + 1 < starts.len() && starts[row + 1] <= s {
                    row += 1;
                }
            }
            let r0 = row;
            let last = e.saturating_sub(1);
            let mut r1 = r0;
            while r1 + 1 < starts.len() && starts[r1 + 1] <= last {
                r1 += 1;
            }
            for r in r0..=r1.min(bounds.len() - 1) {
                let (lo, hi) = bounds[r];
                let s_l = s.max(lo).min(hi);
                let e_l = e.min(hi).max(s_l);
                if s_l >= e_l {
                    continue;
                }
                let cs = char_col(src, lo, s_l, ascii[r]);
                let ce = char_col(src, lo, e_l, ascii[r]);
                if ce > cs {
                    f(r + row_base, cs..ce, name);
                }
            }
        }
    }
}

impl Default for Highlighter {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct Node {
    pub id: usize,
    pub kind: String,
    pub start: usize,
    pub end: usize,
    pub field: Option<String>,
    pub start_point: Point,
    pub end_point: Point,
    pub has_error: bool,
    pub is_missing: bool,
    pub named: bool,
    pub children: Vec<Node>,
}

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub row: usize,
    pub start: usize,
    pub end: usize,
    pub name: String,
}

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capture {
    pub name: String,
    pub start: usize,
    pub end: usize,
}

#[allow(dead_code)]
pub struct Stream {
    lang: Lang,
    parser: Parser,
    tree: Option<Tree>,
    src: String,
    ranges: Vec<(usize, usize)>,
    ranges_dirty: bool,
    query: Option<Query>,
    query_key: Option<(Lang, String)>,
    parse_calls: u64,
    end_point: TsPoint,
    live: bool,
}

#[allow(dead_code)]
impl Stream {
    pub fn new(lang: Lang) -> Self {
        let mut parser = Parser::new();
        let live = parser.set_language(&lang.language()).is_ok();
        Self {
            lang,
            parser,
            tree: None,
            src: String::new(),
            ranges: Vec::new(),
            // Force one `set_included_ranges` before the first parse.
            ranges_dirty: true,
            query: None,
            query_key: None,
            parse_calls: 0,
            end_point: TsPoint { row: 0, column: 0 },
            live,
        }
    }

    pub fn push(&mut self, delta: &str) {
        if !self.live || (delta.is_empty() && self.tree.is_some()) {
            return;
        }
        let old_len = self.src.len();
        let old_end = self.end_point;
        self.src.push_str(delta);
        for b in delta.as_bytes() {
            if *b == b'\n' {
                self.end_point.row += 1;
                self.end_point.column = 0;
            } else {
                self.end_point.column += 1;
            }
        }
        let new_len = self.src.len();

        // The append is zero-width at the old end, so every untouched subtree is reused.
        let edit = InputEdit {
            start_byte: old_len,
            old_end_byte: old_len,
            new_end_byte: new_len,
            start_position: old_end,
            old_end_position: old_end,
            new_end_position: self.end_point,
        };
        if let Some(tree) = self.tree.as_mut() {
            tree.edit(&edit);
        }
        if self.ranges_dirty {
            self.apply_ranges();
        }
        self.parse_calls += 1;
        let parsed = self.parser.parse(self.src.as_bytes(), self.tree.as_ref());
        // A `None` parse means nothing was produced; drop the tree and let the next push start fresh.
        self.tree = parsed;
    }

    pub fn src(&self) -> &str {
        &self.src
    }

    pub fn root(&self) -> Option<Node> {
        Some(node_of(self.tree.as_ref()?.root_node()))
    }

    pub fn set_included_ranges(&mut self, ranges: &[(usize, usize)]) {
        let mut sorted: Vec<(usize, usize)> =
            ranges.iter().copied().filter(|(s, e)| s < e).collect();
        sorted.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(sorted.len());
        for (s, e) in sorted {
            match merged.last_mut() {
                Some(last) if s <= last.1 => last.1 = last.1.max(e),
                _ => merged.push((s, e)),
            }
        }
        self.ranges = merged;
        self.ranges_dirty = true;
    }

    pub fn captures(&mut self, query: &str) -> Vec<Capture> {
        let Some(tree) = self.tree.as_ref() else {
            return Vec::new();
        };
        let stale = self
            .query_key
            .as_ref()
            .is_none_or(|(l, q)| *l != self.lang || q != query);
        if stale {
            match Query::new(&self.lang.language(), query) {
                Ok(q) => {
                    self.query = Some(q);
                    self.query_key = Some((self.lang, query.to_string()));
                }
                Err(_) => {
                    self.query = None;
                    self.query_key = None;
                    return Vec::new();
                }
            }
        }
        let Some(q) = self.query.as_ref() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let names = q.capture_names();
        let mut cursor = QueryCursor::new();
        let mut caps = cursor.captures(q, tree.root_node(), self.src.as_bytes());
        while let Some((m, i)) = caps.next() {
            let cap = m.captures()[*i];
            let name = names.get(cap.index as usize).copied().unwrap_or("");
            out.push(Capture {
                name: name.to_string(),
                start: cap.node.start_byte(),
                end: cap.node.end_byte(),
            });
        }
        out
    }

    pub fn spans(&mut self) -> Vec<Span> {
        let Some(tree) = self.tree.as_ref() else {
            return Vec::new();
        };
        // Process-wide: see [`highlight_query`].
        let Some(query) = highlight_query(self.lang) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        Highlighter::for_each_capture(&self.src, tree, &query, 0, |row, range, name| {
            out.push(Span {
                row,
                start: range.start,
                end: range.end,
                name: name.to_string(),
            });
        });
        out
    }

    pub fn parse_calls(&self) -> u64 {
        self.parse_calls
    }

    fn apply_ranges(&mut self) {
        let len = self.src.len();
        let ranges: Vec<Range> = self
            .ranges
            .iter()
            .map(|&(s, e)| {
                let (s, e) = (s.min(len), e.min(len));
                Range {
                    start_byte: s,
                    end_byte: e,
                    start_point: point_of(&self.src, s).into(),
                    end_point: point_of(&self.src, e).into(),
                }
            })
            .filter(|r| r.start_byte < r.end_byte)
            .collect();
        // Ignoring the result is safe: the ranges were sorted and merged above.
        let _ = self.parser.set_included_ranges(&ranges);
        self.ranges_dirty = false;
    }
}

impl PartialEq for Node {
    fn eq(&self, other: &Self) -> bool {
        // `children` compares recursively, so `id` is the only field left out.
        self.kind == other.kind
            && self.start == other.start
            && self.end == other.end
            && self.field == other.field
            && self.start_point == other.start_point
            && self.end_point == other.end_point
            && self.has_error == other.has_error
            && self.is_missing == other.is_missing
            && self.named == other.named
            && self.children == other.children
    }
}

impl Eq for Node {}

#[allow(dead_code)]
fn node_of(n: tree_sitter::Node<'_>) -> Node {
    Node {
        id: n.id(),
        kind: n.kind().to_string(),
        start: n.start_byte(),
        end: n.end_byte(),
        // The root has no parent, so it is under no field.
        field: None,
        start_point: n.start_position().into(),
        end_point: n.end_position().into(),
        has_error: n.has_error(),
        is_missing: n.is_missing(),
        named: n.is_named(),
        children: children_of(n),
    }
}

fn children_of(n: tree_sitter::Node<'_>) -> Vec<Node> {
    // Navigation rather than `children()`: only the cursor knows a child's field name.
    let mut cursor = n.walk();
    let mut pairs: Vec<(Option<String>, tree_sitter::Node<'_>)> = Vec::new();
    if cursor.goto_first_child() {
        loop {
            pairs.push((cursor.field_name().map(str::to_string), cursor.node()));
            if !cursor.goto_next_sibling() {
                break;
            }
        }
    }
    pairs
        .into_iter()
        .map(|(field, child)| {
            let mut node = node_of(child);
            node.field = field;
            node
        })
        .collect()
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Point {
    pub row: usize,
    pub column: usize,
}

impl From<TsPoint> for Point {
    fn from(p: TsPoint) -> Point {
        Point {
            row: p.row,
            column: p.column,
        }
    }
}

impl From<Point> for TsPoint {
    fn from(p: Point) -> TsPoint {
        TsPoint {
            row: p.row,
            column: p.column,
        }
    }
}

#[allow(dead_code)]
fn point_of(src: &str, off: usize) -> Point {
    let mut off = off.min(src.len());
    while !src.is_char_boundary(off) {
        off -= 1;
    }
    let upto = &src[..off];
    match upto.rfind('\n') {
        Some(nl) => Point {
            row: upto.bytes().filter(|b| *b == b'\n').count(),
            column: off - nl - 1,
        },
        None => Point {
            row: 0,
            column: off,
        },
    }
}

fn char_pos(lines: &[Vec<char>], p: tree_sitter::Point) -> (usize, usize) {
    let Some(line) = lines.get(p.row) else {
        return (p.row, 0);
    };
    let mut bytes = 0usize;
    let mut col = 0usize;
    for ch in line {
        if bytes >= p.column {
            break;
        }
        bytes += ch.len_utf8();
        col += 1;
    }
    (p.row, col)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Instant;

    fn buf_named(name: &str, text: &str) -> Buffer {
        let mut b = Buffer::new();
        b.set_rows(text.lines().map(|l| l.chars().collect()).collect());
        b.name = Some(PathBuf::from(name));
        b
    }

    fn style_at(hl: &Highlighter, row: usize, col: usize) -> Option<Style> {
        hl.style_at(Pos { row, col })
    }

    #[test]
    fn classes_name_the_tokens_of_raw_text_without_a_buffer() {
        let src = "let done = build(); // tail\n";
        let mut hl = Highlighter::new();
        let grid = hl.classes(src, Lang::Rust);
        assert_eq!(
            grid.len(),
            2,
            "one row per \\n-split line, trailing piece included"
        );
        let row = &grid[0];
        assert_eq!(row.len(), src.lines().next().unwrap().len());
        // A plain identifier is captured by nothing and stays `None`.
        let class = |needle: &str| {
            let at = src.find(needle).unwrap();
            row[at].clone()
        };
        assert_eq!(class("let").as_deref(), Some("keyword"));
        assert_eq!(class("build").as_deref(), Some("function"));
        assert_eq!(class("// tail").as_deref(), Some("comment"));
        assert_eq!(class("(").as_deref(), Some("punctuation.bracket"));
        assert_eq!(class("done"), None);
        assert!(grid[1].iter().all(|c| c.is_none()), "empty tail row");
    }

    #[test]
    fn classes_of_empty_text_is_one_empty_row_not_a_panic() {
        let mut hl = Highlighter::new();
        let grid = hl.classes("", Lang::Rust);
        assert_eq!(grid.len(), 1, "'' splits to one empty line");
        assert!(grid[0].is_empty());
    }

    #[test]
    fn a_multibyte_character_shifts_nothing_but_its_own_cell() {
        let src = "let s = \"a—b\"; // dash\nlet done = build(); // tail\n";
        // Char column of `needle`: `find` answers bytes, the grid is one cell per char.
        let col_of = |line: &str, needle: &str| {
            let b = line.find(needle).unwrap();
            line[..b].chars().count()
        };
        let mut hl = Highlighter::new();
        let grid = hl.classes(src, Lang::Rust);
        assert_eq!(grid.len(), 3, "one row per \\n-split line, tail included");

        // The line with the dash: the closing quote must stay in the string capture.
        let l0 = src.split('\n').next().unwrap();
        assert_eq!(grid[0][col_of(l0, "let")].as_deref(), Some("keyword"));
        assert_eq!(
            grid[0][col_of(l0, "—")].as_deref(),
            Some("string"),
            "the dash itself is inside the string literal"
        );
        let close = col_of(l0, "b\"") + 1;
        assert_eq!(
            grid[0][close].as_deref(),
            Some("string"),
            "the closing quote is still inside the capture"
        );
        assert_eq!(grid[0][col_of(l0, "// dash")].as_deref(), Some("comment"));

        // The line after it, where the line-offset bug lived.
        let l1 = src.split('\n').nth(1).unwrap();
        assert_eq!(grid[1][col_of(l1, "let")].as_deref(), Some("keyword"));
        assert_eq!(grid[1][col_of(l1, "build")].as_deref(), Some("function"));
        assert_eq!(grid[1][col_of(l1, "// tail")].as_deref(), Some("comment"));
        assert!(grid[2].iter().all(|c| c.is_none()), "empty tail row");
    }

    #[test]
    fn detects_languages() {
        assert_eq!(detect(Some(Path::new("a/b.rs")), None), Some(Lang::Rust));
        assert_eq!(detect(Some(Path::new("main.go")), None), Some(Lang::Go));
        assert_eq!(detect(Some(Path::new("run.SH")), None), Some(Lang::Bash));
        assert_eq!(detect(Some(Path::new("x.py")), None), Some(Lang::Python));
        assert_eq!(detect(Some(Path::new("x.pyw")), None), Some(Lang::Python));
        assert_eq!(detect(Some(Path::new("x.c")), None), Some(Lang::C));
        assert_eq!(detect(Some(Path::new("x.h")), None), Some(Lang::C));
        for ext in ["cpp", "cc", "cxx", "hpp", "hh", "hxx"] {
            assert_eq!(
                detect(Some(Path::new(&format!("x.{ext}"))), None),
                Some(Lang::Cpp),
                "{ext}"
            );
        }
        assert_eq!(detect(Some(Path::new("q.aql")), None), Some(Lang::Aql));
        assert_eq!(detect(Some(Path::new("x.cs")), None), Some(Lang::CSharp));
        assert_eq!(detect(Some(Path::new("x.swift")), None), Some(Lang::Swift));
        for ext in ["scala", "sc"] {
            assert_eq!(
                detect(Some(Path::new(&format!("x.{ext}"))), None),
                Some(Lang::Scala),
                "{ext}"
            );
        }
        for ext in ["ps1", "psm1", "psd1"] {
            assert_eq!(
                detect(Some(Path::new(&format!("x.{ext}"))), None),
                Some(Lang::PowerShell),
                "{ext}"
            );
        }
        for ext in ["ex", "exs"] {
            assert_eq!(
                detect(Some(Path::new(&format!("x.{ext}"))), None),
                Some(Lang::Elixir),
                "{ext}"
            );
        }
        for ext in ["kt", "kts"] {
            assert_eq!(
                detect(Some(Path::new(&format!("x.{ext}"))), None),
                Some(Lang::Kotlin),
                "{ext}"
            );
        }
        assert_eq!(detect(Some(Path::new("x.hs")), None), Some(Lang::Haskell));
        for ext in ["hcl", "tf", "tfvars"] {
            assert_eq!(
                detect(Some(Path::new(&format!("x.{ext}"))), None),
                Some(Lang::Hcl),
                "{ext}"
            );
        }
        assert_eq!(detect(Some(Path::new("x.nix")), None), Some(Lang::Nix));
        assert_eq!(detect(Some(Path::new("x.sol")), None), Some(Lang::Solidity));
        assert_eq!(detect(Some(Path::new("x.zig")), None), Some(Lang::Zig));
        assert_eq!(detect(Some(Path::new("x.r")), None), Some(Lang::R));
        assert_eq!(detect(Some(Path::new("x.dart")), None), Some(Lang::Dart));
        for ext in ["ml", "mli"] {
            assert_eq!(
                detect(Some(Path::new(&format!("x.{ext}"))), None),
                Some(Lang::Ocaml),
                "{ext}"
            );
        }
        for ext in ["m", "mm"] {
            assert_eq!(
                detect(Some(Path::new(&format!("x.{ext}"))), None),
                Some(Lang::Objc),
                "{ext}"
            );
        }
        assert_eq!(
            detect(Some(Path::new("x.proto")), None),
            Some(Lang::Protobuf)
        );
        for ext in ["xml", "xsd", "xsl", "xslt"] {
            assert_eq!(
                detect(Some(Path::new(&format!("x.{ext}"))), None),
                Some(Lang::Xml),
                "{ext}"
            );
        }
        assert_eq!(detect(Some(Path::new("x.cmake")), None), Some(Lang::Cmake));
        assert_eq!(
            detect(Some(Path::new("CMakeLists.txt")), None),
            Some(Lang::Cmake)
        );
        assert_eq!(detect(Some(Path::new("x.jl")), None), Some(Lang::Julia));
        for ext in ["erl", "hrl"] {
            assert_eq!(
                detect(Some(Path::new(&format!("x.{ext}"))), None),
                Some(Lang::Erlang),
                "{ext}"
            );
        }
        for ext in ["graphql", "gql"] {
            assert_eq!(
                detect(Some(Path::new(&format!("x.{ext}"))), None),
                Some(Lang::Graphql),
                "{ext}"
            );
        }
        assert_eq!(
            detect(Some(Path::new("bracket.scad")), None),
            Some(Lang::OpenScad)
        );
        assert_eq!(detect(Some(Path::new("x.json")), None), Some(Lang::Json));
        assert_eq!(
            detect(Some(Path::new("x.lisp")), None),
            Some(Lang::CommonLisp)
        );
        assert_eq!(
            detect(Some(Path::new("x.cl")), None),
            Some(Lang::CommonLisp)
        );
        assert_eq!(
            detect(Some(Path::new("x.lsp")), None),
            Some(Lang::CommonLisp)
        );
        assert_eq!(
            detect(Some(Path::new("sys.asd")), None),
            Some(Lang::CommonLisp)
        );
        assert_eq!(
            detect(Some(Path::new("a.js")), None),
            Some(Lang::JavaScript)
        );
        assert_eq!(
            detect(Some(Path::new("a.mjs")), None),
            Some(Lang::JavaScript)
        );
        assert_eq!(
            detect(Some(Path::new("a.ts")), None),
            Some(Lang::TypeScript)
        );
        assert_eq!(detect(Some(Path::new("a.tsx")), None), Some(Lang::Tsx));
        assert_eq!(detect(Some(Path::new("a.md")), None), Some(Lang::Markdown));
        assert_eq!(detect(Some(Path::new("a.toml")), None), Some(Lang::Toml));
        assert_eq!(detect(Some(Path::new("a.yaml")), None), Some(Lang::Yaml));
        assert_eq!(detect(Some(Path::new("a.yml")), None), Some(Lang::Yaml));
        assert_eq!(detect(Some(Path::new("a.html")), None), Some(Lang::Html));
        assert_eq!(detect(Some(Path::new("a.htm")), None), Some(Lang::Html));
        assert_eq!(detect(Some(Path::new("a.css")), None), Some(Lang::Css));
        assert_eq!(detect(Some(Path::new("a.lua")), None), Some(Lang::Lua));
        assert_eq!(detect(Some(Path::new("a.rb")), None), Some(Lang::Ruby));
        assert_eq!(detect(Some(Path::new("a.php")), None), Some(Lang::Php));
        assert_eq!(detect(Some(Path::new("A.java")), None), Some(Lang::Java));
        assert_eq!(detect(Some(Path::new("build.mk")), None), Some(Lang::Make));
        assert_eq!(
            detect(Some(Path::new("x.dockerfile")), None),
            Some(Lang::Dockerfile)
        );
        assert_eq!(detect(Some(Path::new("a.ini")), None), Some(Lang::Ini));
        assert_eq!(detect(Some(Path::new("a.cfg")), None), Some(Lang::Ini));
        assert_eq!(detect(Some(Path::new("a.diff")), None), Some(Lang::Diff));
        assert_eq!(detect(Some(Path::new("a.patch")), None), Some(Lang::Diff));
        assert_eq!(detect(Some(Path::new("a.el")), None), Some(Lang::Elisp));
        assert_eq!(detect(Some(Path::new("a.scm")), None), Some(Lang::Scheme));
        assert_eq!(detect(Some(Path::new("a.sql")), None), Some(Lang::Sql));
        assert_eq!(detect(Some(Path::new("a.clj")), None), Some(Lang::Clojure));
        assert_eq!(detect(Some(Path::new("a.edn")), None), Some(Lang::Clojure));
        assert_eq!(detect(None, None), None);
    }

    // Files known by name, not extension.
    #[test]
    fn detects_filenames() {
        assert_eq!(detect(Some(Path::new("Makefile")), None), Some(Lang::Make));
        assert_eq!(detect(Some(Path::new("makefile")), None), Some(Lang::Make));
        assert_eq!(
            detect(Some(Path::new("GNUmakefile")), None),
            Some(Lang::Make)
        );
        assert_eq!(
            detect(Some(Path::new("Makefile.dev")), None),
            Some(Lang::Make)
        );
        assert_eq!(
            detect(Some(Path::new("Dockerfile")), None),
            Some(Lang::Dockerfile)
        );
        assert_eq!(
            detect(Some(Path::new("dockerfile.prod")), None),
            Some(Lang::Dockerfile)
        );
        assert_eq!(detect(Some(Path::new(".gitconfig")), None), Some(Lang::Ini));
        assert_eq!(
            detect(Some(Path::new(".editorconfig")), None),
            Some(Lang::Ini)
        );
        // A directory component must not count: only the file name is matched.
        assert_eq!(detect(Some(Path::new("dockerfile/x.txt")), None), None);
    }

    #[test]
    fn detects_shebang_languages() {
        assert_eq!(
            detect(Some(Path::new("letibot")), Some("#!/bin/sh")),
            Some(Lang::Bash)
        );
        assert_eq!(
            detect(Some(Path::new("letibot")), Some("#!/usr/bin/env bash")),
            Some(Lang::Bash)
        );
        assert_eq!(
            detect(Some(Path::new("letibot")), Some("#! /bin/sh")),
            Some(Lang::Bash)
        );
        assert_eq!(
            detect(Some(Path::new("letibot")), Some("#!/usr/bin/env python3")),
            Some(Lang::Python)
        );
        assert_eq!(
            detect(
                Some(Path::new("letibot")),
                Some("#!/usr/bin/env -S python3 -u")
            ),
            Some(Lang::Python)
        );
        assert_eq!(
            detect(Some(Path::new("letibot")), Some("#!/usr/bin/sbcl --script")),
            Some(Lang::CommonLisp)
        );
        assert_eq!(
            detect(Some(Path::new("letibot")), Some("#!/usr/bin/env clisp")),
            Some(Lang::CommonLisp)
        );
        assert_eq!(
            detect(Some(Path::new("letibot")), Some("#!/usr/bin/node")),
            Some(Lang::JavaScript)
        );
        assert_eq!(
            detect(Some(Path::new("letibot")), Some("#!/usr/bin/env ruby")),
            Some(Lang::Ruby)
        );
        assert_eq!(
            detect(Some(Path::new("letibot")), Some("#!/usr/bin/php")),
            Some(Lang::Php)
        );
        assert_eq!(
            detect(Some(Path::new("letibot")), Some("#!/usr/bin/lua5.4")),
            Some(Lang::Lua)
        );
        // No grammar for the interpreter, or no shebang at all.
        assert_eq!(
            detect(Some(Path::new("letibot")), Some("#!/usr/bin/perl")),
            None
        );
        assert_eq!(detect(Some(Path::new("letibot")), Some("echo hi")), None);
        // A known extension still wins over the shebang.
        assert_eq!(
            detect(Some(Path::new("x.py")), Some("#!/bin/sh")),
            Some(Lang::Python)
        );
    }

    #[test]
    fn highlights_rust() {
        let b = buf_named(
            "t.rs",
            "fn main() -> i32 {\n    let x = 42; // fourty two\n    x\n}",
        );
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 0).is_some()); // "fn" keyword
        assert!(style_at(&hl, 0, 3).is_some()); // "main" function
        let line1: String = b.row(1).iter().collect();
        assert!(style_at(&hl, 1, line1.find('4').unwrap()).is_some()); // 42
        assert!(style_at(&hl, 1, line1.find("fourty").unwrap()).is_some()); // comment
        assert!(style_at(&hl, 1, line1.find('x').unwrap()).is_none()); // plain local
    }

    #[test]
    fn highlights_go() {
        let b = buf_named(
            "t.go",
            "package main\n\nfunc Add(a int) int {\n\treturn a + 1\n}",
        );
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 0).is_some()); // "package" keyword
        assert!(style_at(&hl, 2, 5).is_some()); // "Add" function
    }

    #[test]
    fn highlights_python() {
        let b = buf_named("t.py", "def fn(x):\n    return x\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 0).is_some()); // "def" keyword
        assert!(style_at(&hl, 0, 4).is_some()); // "fn" function
    }

    #[test]
    fn highlights_cpp() {
        // The crate's query leaves comments, plain strings, numbers and ordinary calls
        // uncaptured; the report that opened this had `new`, a type and a raw string
        // coloured and nothing else.
        let src = "// note\nvoid Flags::addOption(int n) {\n  auto s = \"text\";\n  setIntroducedIn(30906);\n}\n";
        let b = buf_named("t.cpp", src);
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        let on = |text: &str| {
            let (row, col) = src
                .lines()
                .enumerate()
                .find_map(|(r, l)| l.find(text).map(|c| (r, l[..c].chars().count())))
                .unwrap_or_else(|| panic!("{text:?} is not in the fixture"));
            style_at(&hl, row, col)
        };
        assert_eq!(on("// note").map(|s| s.top()), Some(Role::Comment));
        assert!(on("void").is_some(), "a primitive type");
        assert!(on("addOption").is_some(), "a plain declarator");
        assert_eq!(on("\"text\"").map(|s| s.top()), Some(Role::StringLit));
        assert!(on("30906").is_some(), "a number literal");
        assert!(on("setIntroducedIn").is_some(), "a call");
    }

    #[test]
    fn highlights_cpp_preproc_conditionals_leave_the_body_plain() {
        // A conditional node spans the whole #ifdef region; capturing the node
        // painted every uncaptured identifier of its body as a keyword.
        let src = "#define FLAG 1\n#ifdef FLAG\nint enabled = 0;\n#else\nint disabled = 0;\n#endif\n#ifndef OTHER\nint plain = 2;\n#endif\n";
        let b = buf_named("t.cpp", src);
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        let on = |text: &str| {
            let (row, col) = src
                .lines()
                .enumerate()
                .find_map(|(r, l)| l.find(text).map(|c| (r, l[..c].chars().count())))
                .unwrap_or_else(|| panic!("{text:?} is not in the fixture"));
            style_at(&hl, row, col)
        };
        assert_eq!(on("#ifdef").map(|s| s.top()), Some(Role::Keyword));
        assert_eq!(on("#else").map(|s| s.top()), Some(Role::Keyword));
        assert_eq!(on("#endif").map(|s| s.top()), Some(Role::Keyword));
        assert_eq!(on("#ifndef").map(|s| s.top()), Some(Role::Keyword));
        assert!(
            on("enabled").is_none(),
            "a plain identifier in the #ifdef body"
        );
        assert!(
            on("disabled").is_none(),
            "a plain identifier in the #else body"
        );
        assert!(
            on("plain").is_none(),
            "a plain identifier in the #ifndef body"
        );
    }

    #[test]
    fn highlights_objc() {
        // The C rules the crate's `; inherits: c` names are not applied by rano
        // itself, so keywords, types, strings and numbers were plain; a plain
        // struct field must stay plain too (the C query's `@property` paints it
        // as a number).
        let src = "#define MAX_N 8\n// note\nstruct Point { int x; };\nint add(int n) {\n    NSString *s = @\"text\";\n    return n + MAX_N;\n}\n";
        let b = buf_named("t.m", src);
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        let on = |text: &str| {
            let (row, col) = src
                .lines()
                .enumerate()
                .find_map(|(r, l)| l.find(text).map(|c| (r, l[..c].chars().count())))
                .unwrap_or_else(|| panic!("{text:?} is not in the fixture"));
            style_at(&hl, row, col)
        };
        assert_eq!(on("#define").map(|s| s.top()), Some(Role::Keyword));
        assert_eq!(on("MAX_N").map(|s| s.top()), Some(Role::NumberLit));
        assert_eq!(on("8").map(|s| s.top()), Some(Role::NumberLit));
        assert_eq!(on("// note").map(|s| s.top()), Some(Role::Comment));
        assert_eq!(on("struct").map(|s| s.top()), Some(Role::Keyword));
        assert_eq!(on("Point").map(|s| s.top()), Some(Role::TypeName));
        assert_eq!(on("x;").map(|s| s.top()), None, "a plain struct field");
        assert_eq!(on("int").map(|s| s.top()), Some(Role::TypeName));
        assert_eq!(on("add").map(|s| s.top()), Some(Role::FuncName));
        assert_eq!(on("NSString").map(|s| s.top()), Some(Role::TypeName));
        assert_eq!(on("\"text\"").map(|s| s.top()), Some(Role::StringLit));
        assert_eq!(on("n + MAX_N").map(|s| s.top()), None, "a plain parameter");
    }

    #[test]
    fn highlights_cpp_members_macros_and_qualified_names() {
        let src = "#define DEBUG_POS 5\n#define PAIR(name, value) name\nstatic void f(int * p) {\n    int n = p->n_pp;\n    std::setlocale(LC_NUMERIC, \"C\");\n    if (p == NULL) return;\n    p->clear();\n}\nV8_EXPORT const char* g() { return 0; }\n";
        let b = buf_named("t.cpp", src);
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        let on = |text: &str| {
            let (row, col) = src
                .lines()
                .enumerate()
                .find_map(|(r, l)| l.find(text).map(|c| (r, l[..c].chars().count())))
                .unwrap_or_else(|| panic!("{text:?} is not in the fixture"));
            style_at(&hl, row, col)
        };
        assert_eq!(on("5").map(|s| s.top()), Some(Role::NumberLit));
        assert_eq!(on("NULL").map(|s| s.top()), Some(Role::NumberLit));
        assert_eq!(on("n_pp").map(|s| s.top()), Some(Role::NumberLit));
        assert_eq!(on("clear").map(|s| s.top()), Some(Role::FuncName));
        assert_eq!(on("std").map(|s| s.top()), Some(Role::TypeName));
        assert_eq!(on("::").map(|s| s.top()), Some(Role::Punctuation));
        assert_eq!(on("char").map(|s| s.top()), Some(Role::TypeName));
        let grid = hl.classes(src, Lang::Cpp);
        let line1 = src.lines().nth(1).unwrap();
        let name = line1.find("name").unwrap();
        assert_eq!(grid[1][name].as_deref(), Some("variable"));
    }

    #[test]
    fn highlights_c() {
        let b = buf_named("t.c", "int main(void) {\n    return 0;\n}\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 0).is_some()); // "int" type
        assert!(style_at(&hl, 0, 4).is_some()); // "main" function
    }

    #[test]
    fn highlights_json() {
        let b = buf_named("t.json", "{\"k\": 1}\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 1).is_some()); // "k" property
        assert!(style_at(&hl, 0, 6).is_some()); // 1 number
    }

    #[test]
    fn highlights_commonlisp() {
        let b = buf_named(
            "t.lisp",
            ";; greet\n(defun greet (name)\n  (format t \"Hello, ~a!\" name))\n",
        );
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 0).is_some()); // comment
        assert!(style_at(&hl, 1, 1).is_some()); // defun keyword
        assert!(style_at(&hl, 1, 7).is_some()); // greet, the defined function
        assert!(style_at(&hl, 1, 14).is_none()); // plain parameter
        let line2: String = b.row(2).iter().collect();
        assert!(style_at(&hl, 2, line2.find("format").unwrap()).is_some()); // call head
        assert!(style_at(&hl, 2, line2.find(" t ").unwrap() + 1).is_some()); // t constant
        assert!(style_at(&hl, 2, line2.find('~').unwrap()).is_some()); // ~a directive
        assert!(style_at(&hl, 2, line2.find("name").unwrap()).is_none()); // plain argument
    }

    // The query must speak the vocabulary `theme` maps: a name it does not know renders uncoloured.
    #[test]
    fn commonlisp_classes_use_the_shared_vocabulary() {
        let src = "(defun greet (x) :hello)\n";
        let mut hl = Highlighter::new();
        let grid = hl.classes(src, Lang::CommonLisp);
        let row = &grid[0];
        assert_eq!(row[src.find("defun").unwrap()].as_deref(), Some("keyword"));
        assert_eq!(row[src.find("greet").unwrap()].as_deref(), Some("function"));
        assert_eq!(
            row[src.find(":hello").unwrap()].as_deref(),
            Some("constant")
        );
        // Plain symbols are captured as "variable" for embedders; `theme`
        assert_eq!(
            row[src.find("(x)").unwrap() + 1].as_deref(),
            Some("variable")
        );
    }

    #[test]
    fn highlights_commonlisp_keyword_marker_hash() {
        let b = buf_named("t.lisp", "#:foo\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert_eq!(style_at(&hl, 0, 0).map(|s| s.top()), Some(Role::NumberLit)); // "#"
        assert!(style_at(&hl, 0, 1).is_some()); // foo
    }

    #[test]
    fn highlights_erlang_macro_question_mark() {
        let src = "-module(m).\n-define(X, ?MODULE).\n";
        let b = buf_named("t.erl", src);
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        let at = |row: usize, col: usize| style_at(&hl, row, col).map(|s| s.top());
        assert_eq!(at(1, 11), Some(Role::Keyword)); // "?" of ?MODULE
        assert!(at(1, 12).is_some(), "MODULE");
    }

    #[test]
    fn highlights_javascript() {
        let b = buf_named("t.js", "const x = 1;\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 0).is_some()); // const keyword
        assert!(style_at(&hl, 0, 10).is_some()); // 1 number
    }

    #[test]
    fn highlights_typescript() {
        let b = buf_named("t.ts", "const x: number = 1;\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 0).is_some()); // const keyword
        assert!(style_at(&hl, 0, 9).is_some()); // number builtin type
    }

    // TSX = the TypeScript query plus the JSX addendum; `/>` on a
    // self-closing element is captured only by the addendum.
    #[test]
    fn highlights_tsx() {
        let src = "const x: number = 1;\nconst el = <Home />;\nexport default function App() {\n  return <Shell><Home /></Shell>;\n}\n";
        let b = buf_named("t.tsx", src);
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 0).is_some()); // const keyword
        assert!(style_at(&hl, 0, 9).is_some()); // number builtin type
        let grid = hl.classes(src, Lang::Tsx);
        let line1 = src.lines().nth(1).unwrap();
        let close = line1.find("/>").unwrap();
        assert_eq!(grid[1][close].as_deref(), Some("punctuation.bracket"));
        assert_eq!(grid[1][close + 1].as_deref(), Some("punctuation.bracket"));
    }

    // The markdown query is rano's own; assert the capture names.
    #[test]
    fn markdown_classes_name_the_block_structure() {
        let src = "# Title\n\n- item\n\n```rust\nfn main() {}\n```\n";
        let mut hl = Highlighter::new();
        let grid = hl.classes(src, Lang::Markdown);
        let row0 = &grid[0];
        assert_eq!(row0[0].as_deref(), Some("keyword")); // `#`
        assert_eq!(row0[2].as_deref(), Some("type")); // Title
        assert_eq!(grid[2][0].as_deref(), Some("punctuation.bracket")); // `-`
        assert_eq!(grid[4][0].as_deref(), Some("punctuation.bracket")); // fence
        assert_eq!(grid[4][3].as_deref(), Some("attribute")); // rust info string
        assert_eq!(grid[5][0].as_deref(), Some("text.literal")); // fence content
        // The whole body is one literal run: the fence is not parsed as Rust.
        assert_eq!(grid[5][3].as_deref(), Some("text.literal"));
        assert_eq!(grid[5][0], grid[5][3]);
    }

    #[test]
    fn highlights_toml() {
        let b = buf_named("t.toml", "key = \"v\"\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 0).is_some()); // key property
        assert!(style_at(&hl, 0, 7).is_some()); // "v" string
    }

    #[test]
    fn highlights_yaml() {
        let b = buf_named("t.yaml", "key: value # note\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 0).is_some()); // key property
        assert!(style_at(&hl, 0, 11).is_some()); // comment
    }

    #[test]
    fn highlights_html() {
        let b = buf_named("t.html", "<div class=\"x\">t</div>\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 1).is_some()); // div tag
        assert!(style_at(&hl, 0, 5).is_some()); // class attribute
    }

    #[test]
    fn highlights_css() {
        let b = buf_named("t.css", "a {\n  color: red;\n}\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 0).is_some()); // a tag selector
        assert!(style_at(&hl, 1, 2).is_some()); // color property
    }

    #[test]
    fn highlights_lua() {
        let b = buf_named("t.lua", "local x = 1\nfunction f() end\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 0).is_some()); // local keyword
        assert!(style_at(&hl, 1, 9).is_some()); // f function
    }

    #[test]
    fn highlights_ruby() {
        let b = buf_named("t.rb", "def foo\n  1\nend\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 0).is_some()); // def keyword
        assert!(style_at(&hl, 0, 4).is_some()); // foo method
    }

    #[test]
    fn highlights_php() {
        let b = buf_named("t.php", "<?php\nfunction f() {}\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 1, 0).is_some()); // function keyword
        assert!(style_at(&hl, 1, 9).is_some()); // f function
    }

    #[test]
    fn highlights_java() {
        let b = buf_named("A.java", "class A {\n  void m() {}\n}\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 0).is_some()); // class keyword
        assert!(style_at(&hl, 1, 2).is_some()); // void type
        assert!(style_at(&hl, 1, 7).is_some()); // m method
    }

    #[test]
    fn highlights_make() {
        let b = buf_named("Makefile", "all:\n\techo hi\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 0).is_some()); // all target
        assert!(style_at(&hl, 0, 3).is_some()); // : rule delimiter
    }

    #[test]
    fn highlights_make_comments_in_conditionals() {
        // A tab-indented line inside a conditional parses as a recipe's shell
        // text, not a comment node; a shell comment there is still a comment.
        let src = "ifeq ($(X),1)\n\t# a tab comment\n\tX = 1\nendif\n";
        let b = buf_named("Makefile", src);
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert_eq!(style_at(&hl, 0, 0).map(|s| s.top()), Some(Role::Keyword));
        assert_eq!(style_at(&hl, 1, 1).map(|s| s.top()), Some(Role::Comment));
    }

    #[test]
    fn highlights_scala() {
        let src = "package org.example\nimport scala.collection.immutable._\nimport scala.util.Vector\n\nclass A {\n  val n = 1\n}\n";
        let b = buf_named("t.scala", src);
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        let on = |text: &str| {
            let (row, col) = src
                .lines()
                .enumerate()
                .find_map(|(r, l)| l.find(text).map(|c| (r, l[..c].chars().count())))
                .unwrap_or_else(|| panic!("{text:?} is not in the fixture"));
            style_at(&hl, row, col)
        };
        assert_eq!(on("package").map(|s| s.top()), Some(Role::Keyword));
        assert_eq!(on("org").map(|s| s.top()), Some(Role::TypeName));
        assert_eq!(on("example").map(|s| s.top()), Some(Role::TypeName));
        assert_eq!(on("collection").map(|s| s.top()), Some(Role::TypeName));
        assert_eq!(on("immutable").map(|s| s.top()), Some(Role::TypeName));
        assert_eq!(on("_").map(|s| s.top()), Some(Role::TypeName));
        assert_eq!(on("Vector").map(|s| s.top()), Some(Role::TypeName));
        assert_eq!(on("=").map(|s| s.top()), Some(Role::Keyword));
    }

    #[test]
    fn highlights_dockerfile() {
        let b = buf_named("Dockerfile", "FROM alpine:3\nRUN echo hi\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 0).is_some()); // FROM keyword
        assert!(style_at(&hl, 1, 0).is_some()); // RUN keyword
    }

    #[test]
    fn highlights_ini() {
        let b = buf_named("t.ini", "[sec]\nk = v\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 1).is_some()); // sec section
        assert!(style_at(&hl, 1, 0).is_some()); // k setting name
    }

    #[test]
    fn highlights_diff() {
        let b = buf_named("t.diff", "--- a/f\n+++ b/f\n@@ -1 +1 @@\n-old\n+new\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        // Git's colours: a deletion is red, an addition green, the hunk cyan, file names bold.
        let role = |r: usize| style_at(&hl, r, 0).map(|s| s.top());
        assert_eq!(role(3), Some(Role::Failure), "-old");
        assert_eq!(role(4), Some(Role::Success), "+new");
        assert_eq!(role(2), Some(Role::Code), "@@");
        for r in [0, 1] {
            let s = style_at(&hl, r, 0).expect("file header styled");
            assert_eq!(
                s,
                Style::of(Role::Strong),
                "row {r}: bold in its own colour"
            );
        }
        // `diff --git` is a file header too, not red.
        let b = buf_named(
            "t.diff",
            "diff --git a/f b/f\nindex 83b737f..1c2d3e4 100644\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+b\n",
        );
        hl.refresh(&b);
        let s = style_at(&hl, 0, 0).expect("styled");
        assert_eq!(s, Style::of(Role::Strong), "{s:?}");
        // The metadata (`index`, modes) is dim, past the word itself.
        let dim = (0..30)
            .filter_map(|c| style_at(&hl, 1, c).map(|s| s.top()))
            .next();
        assert_eq!(dim, Some(Role::Comment), "index line dim");
    }

    const DIFF3: &str = "impl Client {\n    pub fn new(base_url: &str) -> Self {\n        Client {\n            base_url: base_url.to_string(),\n<<<<<<< HEAD\n            timeout: Duration::from_secs(30),\n||||||| 83b737f\n            timeout: Duration::from_secs(10),\n=======\n            timeout: Duration::from_secs(5),\n>>>>>>> feature/retry\n        }\n    }\n\n    pub fn get(&self, path: &str) -> u32 {\n        1\n    }\n}\n";

    #[test]
    fn conflict_markers_are_found_only_inside_a_conflict() {
        assert_eq!(conflict_marker_lines(DIFF3), vec![4, 6, 8, 10]);
        // A setext underline is not a marker, and neither is a lone `=======`.
        assert!(conflict_marker_lines("Title\n=======\n\ntext\n").is_empty());
        let md = "Title\n=======\n<<<<<<< ours\na\n=======\nb\n>>>>>>> theirs\nT2\n=======\n";
        assert_eq!(conflict_marker_lines(md), vec![2, 4, 6]);
        // `<<<<<<<<` (eight) is not a marker.
        assert!(conflict_marker_lines("<<<<<<<< x\n").is_empty());
        // A version keeps every offset, and only its own side.
        let parts = conflict_parts(DIFF3);
        let theirs = version(DIFF3, &parts, Part::Theirs);
        assert_eq!(theirs.len(), DIFF3.len());
        assert_eq!(theirs.lines().nth(4).unwrap().trim(), "", "marker");
        assert_eq!(theirs.lines().nth(5).unwrap().trim(), "", "ours");
        assert_eq!(theirs.lines().nth(9), DIFF3.lines().nth(9), "theirs");
        assert_eq!(theirs.lines().next(), DIFF3.lines().next(), "text");
        assert_eq!(conflict_regions(&parts), vec![(4, 10)]);
    }

    #[test]
    fn a_file_with_conflicts_highlights_as_code_with_tinted_sides() {
        let b = buf_named("client.rs", DIFF3);
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        for row in [4, 6, 8, 10] {
            for col in [0, 3, 6] {
                assert_eq!(
                    style_at(&hl, row, col),
                    Some(conflict_marker_style()),
                    "row {row} col {col}"
                );
            }
        }
        // `timeout` lines and `pub fn get` after the conflict are code again.
        let fn_kw = style_at(&hl, 14, 8).map(|s| s.top());
        assert_eq!(fn_kw, Some(Role::Keyword), "pub fn after the conflict");
        let num = style_at(&hl, 5, 41).expect("ours' 30");
        assert_eq!(
            num.roles().collect::<Vec<_>>(),
            vec![Role::Removed, Role::NumberLit],
            "30 is still a number, and ours is red"
        );
        let tint = |row| style_at(&hl, row, 41).and_then(|s| s.roles().next());
        assert_eq!(tint(7), Some(Role::Faint), "base");
        assert_eq!(tint(9), Some(Role::Added), "theirs");
        assert!(
            style_at(&hl, 3, 12).is_none_or(|s| !s
                .roles()
                .any(|r| matches!(r, Role::Added | Role::Removed | Role::Faint))),
            "shared text"
        );
        assert!(hl.parse_for_diagnostics(&b));
        let rows: Vec<Vec<char>> = DIFF3.lines().map(|l| l.chars().collect()).collect();
        // The conflict is the one diagnostic: no errors from the sides.
        assert_eq!(
            hl.syntax_errors(&rows),
            vec![(
                4,
                0,
                7,
                "merge conflict (M-p shows it side by side)".to_string()
            )]
        );
    }

    #[test]
    fn highlights_elisp() {
        let src = ";; note\n(defun foo (x) 42)\n(setq pair '(a . font-lock-keyword-face))\n(setq label \"hi\")\n(define-derived-mode my-mode fundamental-mode)\n";
        let b = buf_named("t.el", src);
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        let on = |text: &str| {
            let (row, col) = src
                .lines()
                .enumerate()
                .find_map(|(r, l)| l.find(text).map(|c| (r, l[..c].chars().count())))
                .unwrap_or_else(|| panic!("{text:?} is not in the fixture"));
            style_at(&hl, row, col)
        };
        assert_eq!(on(";; note").map(|s| s.top()), Some(Role::Comment));
        assert_eq!(on("defun").map(|s| s.top()), Some(Role::Keyword));
        assert_eq!(on("foo").map(|s| s.top()), Some(Role::FuncName));
        assert_eq!(on("42").map(|s| s.top()), Some(Role::NumberLit));
        assert_eq!(on(".").map(|s| s.top()), Some(Role::Keyword));
        assert_eq!(
            on("font-lock-keyword-face").map(|s| s.top()),
            Some(Role::NumberLit)
        );
        assert_eq!(on("\"hi\"").map(|s| s.top()), Some(Role::StringLit));
        assert_eq!(
            on("define-derived-mode").map(|s| s.top()),
            Some(Role::FuncName)
        );
    }

    /// OpenSCAD: the grammar draws module and function definitions apart from
    /// their calls, and `$fn` is a special variable, not an identifier.
    #[test]
    fn highlights_openscad() {
        let src = "include <shapes.scad>\nuse <MCAD/boxes.scad>\n// A small part\nmodule bracket(w = 5) {\n  color(\"red\") difference() {\n    cube([w, w, 10], center = true);\n    translate([0, 0, 2.5]) sphere(r = 1.25);\n  }\n}\nfunction diag(a, b) = sqrt(a * a + b * b);\nfor (i = [0:2]) {\n  let ($fn = 24) circle(r = i, $fn = $fn);\n}\n";
        let b = buf_named("t.scad", src);
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        let on = |text: &str| {
            let (row, col) = src
                .lines()
                .enumerate()
                .find_map(|(r, l)| l.find(text).map(|c| (r, l[..c].chars().count())))
                .unwrap_or_else(|| panic!("{text:?} is not in the fixture"));
            style_at(&hl, row, col)
        };
        for word in ["include", "use", "module", "function", "for", "let"] {
            assert_eq!(on(word).map(|s| s.top()), Some(Role::Keyword), "{word}");
        }
        assert_eq!(on("// A small part").map(|s| s.top()), Some(Role::Comment));
        assert_eq!(on("\"red\"").map(|s| s.top()), Some(Role::StringLit));
        // Definitions and calls are names; the builtins come from the query's list.
        for word in [
            "bracket",
            "diag",
            "color",
            "difference",
            "cube",
            "translate",
            "sphere",
            "circle",
        ] {
            assert_eq!(on(word).map(|s| s.top()), Some(Role::FuncName), "{word}");
        }
        // A `$` variable is a builtin, which is how rano paints `variable.builtin`.
        assert_eq!(on("$fn").map(|s| s.top()), Some(Role::Keyword));
        for num in ["5", "10", "2.5", "1.25", "24"] {
            assert_eq!(on(num).map(|s| s.top()), Some(Role::NumberLit), "{num}");
        }
    }

    #[test]
    fn highlights_scheme() {
        let b = buf_named("t.scm", "(define (f x) x)\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 1).is_some()); // define keyword
        assert!(style_at(&hl, 0, 9).is_some()); // f function
    }

    #[test]
    fn highlights_sql() {
        let b = buf_named("t.sql", "SELECT a FROM t;\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 0).is_some()); // SELECT keyword
        assert!(style_at(&hl, 0, 9).is_some()); // FROM keyword
    }

    #[test]
    fn highlights_clojure() {
        let b = buf_named("t.clj", "(defn f [x] x)\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 1).is_some()); // defn keyword
        assert!(style_at(&hl, 0, 6).is_some()); // f function
    }

    #[test]
    fn highlights_bash() {
        let b = buf_named("t.sh", "#!/bin/sh\necho \"hello\"\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 0).is_some()); // comment
        assert!(style_at(&hl, 1, 0).is_some()); // echo builtin
    }

    // Extension-less scripts (e.g. ~/bin/letibot) are detected by shebang.
    #[test]
    fn highlights_extensionless_shebang_script() {
        let b = buf_named("letibot", "#!/usr/bin/env bash\necho \"hello\"\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 0).is_some()); // shebang comment
        assert!(style_at(&hl, 1, 0).is_some()); // echo builtin
    }

    #[test]
    fn scratch_buffer_has_no_highlighting() {
        let mut b = Buffer::new();
        b.set_rows(vec!["fn main() {}".chars().collect()]);
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(hl.style_at(Pos { row: 0, col: 0 }).is_none());
    }

    #[test]
    fn multiline_comment_spans_lines() {
        let b = buf_named("t.rs", "/// doc\n/// line two\nfn main() {}");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        assert!(style_at(&hl, 0, 4).is_some()); // "doc"
        assert!(style_at(&hl, 1, 4).is_some()); // "line"
    }

    // A buffer that just shrank must not reuse the incremental tree.
    #[test]
    fn refresh_after_shrink_does_not_panic() {
        let mut b = buf_named("t.sh", "#!/usr/bin/env bash\nbogus_var=9\necho \"ok\"\n");
        let mut hl = Highlighter::new();
        hl.refresh(&b);
        // Delete line 1 char-by-char, re-parsing after every keystroke.
        let line = 1;
        while !b.row(line).is_empty() {
            b.row_mut(line).pop();
            hl.refresh(&b);
        }
        // Grow it again to exercise the other direction too.
        b.row_mut(line).extend("x=1".chars());
    }

    // ---------- the diagnostics parse and the file's bytes ----------

    /// A scratch file for the diagnostics tests: named so a run in parallel cannot collide.
    fn diag_file(tag: &str, ext: &str, body: &[u8]) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("rano_diag_{tag}_{}.{ext}", std::process::id()));
        std::fs::write(&path, body).expect("write the fixture");
        path
    }

    /// The same document diagnosed twice: from the file's bytes, and from the character rebuild.
    /// `modified` is the lever the test has on the choice, and it changes nothing but which
    /// source the parser is handed - the rows, the language and the grammar are the same.
    fn diagnosed_both_ways(path: &Path) -> Vec<(usize, usize, usize, String)> {
        let from_disk = Buffer::from_file(path).expect("read the fixture");
        let mut rebuilt = from_disk.clone();
        rebuilt.modified = true;
        let rows = from_disk.rows_vec();
        let mut a = Highlighter::new();
        let mut b = Highlighter::new();
        let (ok_a, ok_b) = (
            a.parse_for_diagnostics(&from_disk),
            b.parse_for_diagnostics(&rebuilt),
        );
        assert_eq!(ok_a, ok_b, "one path parsed and the other did not");
        let (bytes, text) = (a.syntax_errors(&rows), b.syntax_errors(&rows));
        assert_eq!(
            bytes, text,
            "the byte path and the rebuild disagree on {path:?}"
        );
        bytes
    }

    /// A cost change, not a behaviour one: every document gives the same diagnostics whichever
    /// source the parser was handed. The fixtures are the shapes that decide the path - LF and
    /// no final newline and a bare `\r` at the end go one way, CRLF, a BOM and a merge conflict
    /// the other.
    #[test]
    fn the_byte_path_and_the_rebuild_agree_diagnostic_for_diagnostic() {
        let broken = "fn a() {}\nlet = 3;\nfn b() {}\n";
        let docs: [(&str, Vec<u8>); 8] = [
            ("clean", b"fn main() {}\n".to_vec()),
            ("broken", broken.as_bytes().to_vec()),
            ("no_final_newline", b"fn a() {}\nlet = 3;".to_vec()),
            ("trailing_cr", b"fn a() {}\nlet = 3;\r".to_vec()),
            ("two_final_newlines", b"fn a() {}\nlet = 3;\n\n".to_vec()),
            ("crlf", broken.replace('\n', "\r\n").into_bytes()),
            // The BOM is stripped from the rows, so a byte-order mark is three bytes the
            // document does not have: its own row is where that would show.
            ("bom", "\u{feff}let = 3;\nfn b() {}\n".as_bytes().to_vec()),
            (
                "conflict",
                "<<<<<<< ours\nfn a() {}\n=======\nlet = 3;\n>>>>>>> theirs\n"
                    .as_bytes()
                    .to_vec(),
            ),
        ];
        for (tag, body) in docs {
            let path = diag_file(tag, "rs", &body);
            let got = diagnosed_both_ways(&path);
            let _ = std::fs::remove_file(&path);
            if tag == "clean" {
                assert!(
                    got.is_empty(),
                    "a clean file has nothing to report: {got:?}"
                );
            } else {
                assert!(!got.is_empty(), "{tag}: nothing was reported either way");
            }
        }
    }

    /// A multi-byte character moves a byte column and must not move a diagnostic. The expected
    /// column is counted in characters off the row, so a byte column reaching the gutter fails
    /// here rather than underlining the wrong token.
    #[test]
    fn a_multi_byte_document_lands_its_diagnostic_on_the_same_column_either_way() {
        let body = "let caf\u{e9} = \"na\u{ef}ve caf\u{e9} \u{2615}\";\nlet r\u{e9}sum\u{e9} = caf\u{e9};\nlet na\u{ef}ve = 2 +;\n";
        let path = diag_file("multibyte", "rs", body.as_bytes());
        let got = diagnosed_both_ways(&path);
        let _ = std::fs::remove_file(&path);
        // One diagnostic, on the last row, at the `;` - and in characters, not bytes: the two
        // rows above it hold eight multi-byte characters between them.
        let row: Vec<char> = body.lines().last().unwrap().chars().collect();
        let col = row.iter().take_while(|&&c| c != ';').count();
        assert!(col < row.len(), "the fixture has no `;` on its last row");
        assert_eq!(
            got,
            vec![(2, col, col, "missing identifier".to_string())],
            "diagnostic rows are 0-based and columns count characters"
        );
    }

    /// A file rewritten under an untouched buffer is not that buffer's document: the diagnostics
    /// are the rows', not the new bytes'.
    #[test]
    fn a_file_changed_under_the_buffer_is_diagnosed_as_the_buffer_reads_it() {
        let path = diag_file("changed", "rs", b"fn a() {}\nlet = 3;\n");
        let b = Buffer::from_file(&path).expect("read the fixture");
        let rows = b.rows_vec();
        std::fs::write(&path, "fn a() {\nlet = 3;\n").expect("rewrite the fixture");
        let mut hl = Highlighter::new();
        assert!(hl.parse_for_diagnostics(&b));
        let from_buffer = hl.syntax_errors(&rows);
        // The new file is broken at a different place; had the parser been handed those bytes,
        // the diagnostic would have moved.
        let mut other = Highlighter::new();
        let mut fresh = Buffer::from_file(&path).expect("read it back");
        fresh.modified = true;
        assert!(other.parse_for_diagnostics(&fresh));
        let from_file = other.syntax_errors(&fresh.rows_vec());
        let _ = std::fs::remove_file(&path);
        assert!(!from_buffer.is_empty() && !from_file.is_empty());
        assert_ne!(
            from_buffer, from_file,
            "both the old rows and the new bytes reported the same thing"
        );
    }

    /// A comment-heavy source file: what a vendored or generated module often is, and the shape
    /// in which materialising the document is the largest share of a diagnostics parse - every
    /// row is a `String` allocation for `text()` and one token for the grammar.
    fn big_comment_file(rows: usize) -> String {
        let mut out = String::with_capacity(rows * 46);
        for i in 0..rows {
            out.push_str("# a comment line of ordinary prose number ");
            out.push_str(&i.to_string());
            out.push('\n');
        }
        out
    }

    /// The byte path against the rebuild on one document, as a RATIO: a stall that lands on one
    /// side of one sample moves the ratio, two sides stretched together cannot, and that is what
    /// `best_ratio` judges.
    ///
    /// The fixture is a `.py`, and comment-heavy: a whole-document parse is dominated by the
    /// grammar, so the materialisation shows best where the grammar is cheap and the rows are
    /// many. Measured on this box, the same parse costs 707 per thousand of the rebuild in the
    /// debug profile and 819 in release; on a Rust-code fixture it is ~960, because there the
    /// grammar costs four times what `text()` does. The bound is the release number with room.
    #[test]
    fn the_diagnostics_parse_reads_the_file_bytes_not_a_rebuild() {
        let body = big_comment_file(150_000);
        assert!(
            body.len() > 5 << 20,
            "the fixture must be big: {} B",
            body.len()
        );
        let path = diag_file("bytes_vs_rebuild", "py", body.as_bytes());
        let from_disk = Buffer::from_file(&path).expect("read the fixture");
        // The same rows with the rebuild forced: `modified` is the only lever a test has on the
        // choice, and it changes nothing the parser is handed.
        let mut rebuilt = from_disk.clone();
        rebuilt.modified = true;
        let (bytes_ns, rebuild_ns) = crate::timing::best_ratio(5, || {
            let t = Instant::now();
            assert!(Highlighter::new().parse_for_diagnostics(&from_disk));
            let bytes = t.elapsed().as_nanos();
            let t = Instant::now();
            assert!(Highlighter::new().parse_for_diagnostics(&rebuilt));
            (bytes, t.elapsed().as_nanos())
        });
        let _ = std::fs::remove_file(&path);
        println!(
            "diagnostics parse of {} MiB: {:.1} ms from the file's bytes, {:.1} ms rebuilt from chars",
            body.len() >> 20,
            bytes_ns as f64 / 1e6,
            rebuild_ns as f64 / 1e6,
        );
        assert!(
            bytes_ns * 8 < rebuild_ns * 7,
            "{bytes_ns} ns from the bytes against {rebuild_ns} ns from a rebuild: the bytes did \
             not win an eighth of the parse"
        );
    }

    /// What the row this closes was about, on its own: the source the parser is handed. One read
    /// and one newline count against a pass over every character of the same document - the
    /// ~24 ms per 30 MB the TODO cited, next to what replaces it.
    #[test]
    fn materialising_the_parsers_source_costs_the_read_not_the_rebuild() {
        let body = big_comment_file(150_000);
        let path = diag_file("materialise", "py", body.as_bytes());
        let from_disk = Buffer::from_file(&path).expect("read the fixture");
        let (bytes_ns, rebuild_ns) = crate::timing::best_ratio(5, || {
            let t = Instant::now();
            let bytes = from_disk
                .pristine_bytes()
                .expect("an untouched file has its bytes");
            let got = t.elapsed().as_nanos();
            let t = Instant::now();
            let text = from_disk.text();
            let made = t.elapsed().as_nanos();
            assert_eq!(bytes, text.as_bytes(), "the bytes ARE the document");
            (got, made)
        });
        let _ = std::fs::remove_file(&path);
        println!(
            "materialise {} MiB: {:.1} ms of bytes, {:.1} ms rebuilt from chars",
            body.len() >> 20,
            bytes_ns as f64 / 1e6,
            rebuild_ns as f64 / 1e6,
        );
        assert!(
            bytes_ns * 6 < rebuild_ns,
            "{bytes_ns} ns of bytes against {rebuild_ns} ns of rebuild: sixfold was not reached"
        );
    }
}

#[cfg(test)]
mod stream_tests {
    use super::*;
    use std::time::Instant;

    // ---------- helpers ----------

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn below(&mut self, n: usize) -> usize {
            if n == 0 {
                0
            } else {
                (self.next() % n as u64) as usize
            }
        }
    }

    fn snap(doc: &str, i: usize) -> usize {
        let mut i = i.min(doc.len());
        while !doc.is_char_boundary(i) {
            i -= 1;
        }
        i
    }

    fn cut_points(doc: &str, n: usize, rng: &mut Rng) -> Vec<usize> {
        let step = (doc.len() / n.max(1)).max(1);
        let mut cuts = Vec::with_capacity(n + 1);
        let mut at = step;
        while at < doc.len() {
            cuts.push(snap(doc, at));
            at += step + rng.below(step);
        }
        cuts.push(doc.len());
        cuts.dedup();
        cuts
    }

    fn push_in_pieces(s: &mut Stream, doc: &str, cuts: &[usize]) -> usize {
        let mut at = 0;
        let mut n = 0;
        for &cut in cuts {
            if cut <= at {
                continue;
            }
            s.push(&doc[at..cut]);
            at = cut;
            n += 1;
        }
        n
    }

    fn count_nodes(n: &Node) -> usize {
        1 + n.children.iter().map(count_nodes).sum::<usize>()
    }

    // ---------- documents ----------

    fn rust_doc() -> String {
        let mut s = String::from(
            "//! a module — with an em dash\n\nuse std::fmt;\n\npub struct A { pub x: usize }\n\n",
        );
        for i in 0..30 {
            s.push_str(&format!(
                "/// step {i} → done\npub fn f{i}(x: usize) -> usize {{\n    let y = x * {i} + 1;\n    if y > 100 {{ y / 2 }} else {{ y + {i} }}\n}}\n\n"
            ));
        }
        s.push_str("fn main() {\n    println!(\"{}\", f0(1));\n}\n");
        s
    }

    fn md_doc() -> String {
        let mut s = String::from(MD_HEAD);
        for i in 0..24 {
            s.push_str(&format!(
                "Paragraph {i} with **bold {i}** and `code{i}` and a [link](http://x/{i}) — trailing text.\n\n"
            ));
        }
        s
    }

    const MD_HEAD: &str = "# Streaming\n\nA paragraph with **bold** and `code` and a [link](http://x) — here.\n\n```rust\nfn main() {}\n```\n\n- one\n- two\n\n| a | b |\n| - | - |\n| 1 | 2 |\n\n## Second\n\n";

    fn big_md() -> String {
        let mut s = String::with_capacity(110_000);
        for i in 0..1100 {
            s.push_str(&format!(
                "Paragraph {i} with **bold {i}** and `code{i}` plus a [link](http://x/{i}) and trailing text.\n\n"
            ));
        }
        s
    }

    fn big_rust() -> String {
        let mut s = String::with_capacity(100_000);
        for i in 0..1500 {
            s.push_str(&format!(
                "pub fn f{i}(x: usize) -> usize {{ let y = x * {i}; y + 1 }}\n"
            ));
        }
        s
    }

    // ---------- tree helpers (what a consumer would write) ----------

    fn inline_ranges(root: &Node) -> Vec<(usize, usize)> {
        fn walk(n: &Node, out: &mut Vec<(usize, usize)>) {
            if n.kind == "inline" || n.kind == "pipe_table_cell" {
                let mut at = n.start;
                for c in n.children.iter().filter(|c| c.named) {
                    if c.start > at {
                        out.push((at, c.start));
                    }
                    at = at.max(c.end);
                }
                if at < n.end {
                    out.push((at, n.end));
                }
            }
            for c in &n.children {
                walk(c, out);
            }
        }
        let mut out = Vec::new();
        walk(root, &mut out);
        out.sort_unstable();
        out
    }

    fn nodes_of<'a>(n: &'a Node, kind: &str, out: &mut Vec<&'a Node>) {
        if n.kind == kind {
            out.push(n);
        }
        for c in &n.children {
            nodes_of(c, kind, out);
        }
    }

    fn find<'a>(n: &'a Node, kind: &str) -> Vec<&'a Node> {
        let mut out = Vec::new();
        nodes_of(n, kind, &mut out);
        out
    }

    fn assert_inside(root: &Node, ranges: &[(usize, usize)], what: &str) {
        fn check(n: &Node, ranges: &[(usize, usize)], top: bool, what: &str) {
            if !top {
                assert!(
                    ranges.iter().any(|(a, b)| n.start >= *a && n.end <= *b),
                    "{what}: node {:?} [{}..{}] is outside every included range {ranges:?}",
                    n.kind,
                    n.start,
                    n.end
                );
            }
            for c in &n.children {
                check(c, ranges, false, what);
            }
        }
        check(root, ranges, true, what);
    }

    // ---------- streaming == one push ----------

    fn assert_chunked_equals_whole(lang: Lang, doc: &str, seed: u64) {
        let mut whole = Stream::new(lang);
        whole.push(doc);
        let want = whole.root().expect("one-push tree");
        assert!(
            count_nodes(&want) >= 20,
            "document too small to be useful: {} nodes",
            count_nodes(&want)
        );

        let mut rng = Rng(seed);
        let cuts = cut_points(doc, 7, &mut rng);
        assert!(
            cuts.len() >= 4,
            "expected several chunks, got {}",
            cuts.len()
        );
        let mut chunked = Stream::new(lang);
        let pushes = push_in_pieces(&mut chunked, doc, &cuts);
        assert_eq!(chunked.src(), doc);
        assert_eq!(chunked.root().as_ref(), Some(&want));
        assert_eq!(chunked.parse_calls(), pushes as u64, "one parse per chunk");
        assert_eq!(whole.parse_calls(), 1);
    }

    #[test]
    fn streaming_equals_one_push_for_rust() {
        assert_chunked_equals_whole(Lang::Rust, &rust_doc(), 0x1234_5678_9abc_def0);
    }

    #[test]
    fn streaming_equals_one_push_for_markdown() {
        let doc = md_doc();
        assert!(doc.len() >= 2048, "{} bytes", doc.len());
        assert_chunked_equals_whole(Lang::Markdown, &doc, 0x0fed_cba9_8765_4321);
    }

    // ---------- the two passes ----------

    fn run_two_passes(doc: &str, chunks: usize, seed: u64) -> (Stream, Stream) {
        let mut block = Stream::new(Lang::Markdown);
        let mut inline = Stream::new(Lang::MarkdownInline);
        let mut rng = Rng(seed);
        let cuts = cut_points(doc, chunks, &mut rng);
        let mut at = 0;
        let mut pushed_ranges: Vec<(usize, usize)> = Vec::new();
        let mut steps = 0;
        for &cut in &cuts {
            if cut <= at {
                continue;
            }
            let delta = &doc[at..cut];
            block.push(delta);

            // The previous inline parse must sit inside the ranges it was given.
            if let Some(tree) = inline.root() {
                assert_inside(&tree, &pushed_ranges, "inline tree between pushes");
            }

            let ranges = inline_ranges(&block.root().expect("block tree"));
            for w in ranges.windows(2) {
                assert!(w[0].1 <= w[1].0, "ranges not sorted/disjoint: {ranges:?}");
            }
            for (a, b) in &ranges {
                assert!(a <= b && *b <= delta.len() + at, "{a}..{b} past {cut}");
            }
            inline.set_included_ranges(&ranges);
            inline.push(delta);
            pushed_ranges = ranges;
            at = cut;
            steps += 1;
        }
        assert!(steps >= 2, "the document must really be chunked");
        (block, inline)
    }

    #[test]
    fn two_passes_name_the_inline_constructs() {
        let doc = "# Title\n\nA para with **bold** and `code` here [link](http://x).\n\n| a | b |\n| - | - |\n| 1 | 2 |\n";
        let (block, inline) = run_two_passes(doc, 5, 0xabcd_1234_5678_9f01);

        // The inline stream's ranges come from the block tree, never from a guess.
        let ranges = inline_ranges(&block.root().unwrap());
        assert!(!ranges.is_empty());

        // Its tree covers exactly the first range's start to the last range's end.
        let root = inline.root().expect("inline tree");
        assert_eq!(root.start, ranges.first().unwrap().0);
        assert_eq!(root.end, ranges.last().unwrap().1);
        assert_inside(&root, &ranges, "final inline tree");

        // The inline grammar's own names for the constructs: `strong_emphasis`
        for (kind, want) in [
            ("strong_emphasis", "**bold**"),
            ("code_span", "`code`"),
            ("inline_link", "[link](http://x)"),
        ] {
            let found = find(&root, kind);
            let node = found
                .first()
                .unwrap_or_else(|| panic!("no {kind} in the inline tree"));
            assert_eq!(
                &doc[node.start..node.end],
                want,
                "{kind} at {}..{}",
                node.start,
                node.end
            );
        }

        // The inline stream runs its own grammar: the block kinds are absent.
        assert!(find(&root, "fenced_code_block").is_empty());
        assert!(find(&root, "paragraph").is_empty());

        // A second pass re-reads the same stream; the tree must be stable.
        let again = inline.root().unwrap();
        assert_eq!(again, root);
    }

    #[test]
    fn inline_stream_stays_correct_while_ranges_grow() {
        // The ranges change at the tail on every push while the earlier ones are untouched.
        let doc = md_doc();
        let (block, inline) = run_two_passes(&doc, 12, 0x5555_aaaa_3333_cccc);
        let ranges = inline_ranges(&block.root().unwrap());
        let root = inline.root().expect("inline tree");
        assert_inside(&root, &ranges, "final inline tree");
        assert_eq!(root.start, ranges.first().unwrap().0);
        assert_eq!(root.end, ranges.last().unwrap().1);
        // The head's constructs are still found at their real offsets.
        for (kind, want) in [("strong_emphasis", "**bold**"), ("code_span", "`code`")] {
            let node = find(&root, kind)
                .first()
                .copied()
                .map(|n| &doc[n.start..n.end]);
            assert_eq!(node, Some(want), "{kind}");
        }
    }

    #[test]
    fn included_ranges_are_sorted_merged_and_clamped() {
        let doc = "aaa bbb ccc ddd\n";
        let mut s = Stream::new(Lang::MarkdownInline);
        // Deliberately unsorted, overlapping, inverted and past the end.
        s.set_included_ranges(&[(8, 12), (0, 3), (10, 40), (5, 5), (4, 2)]);
        s.push(doc);
        let root = s.root().unwrap();
        // 8..12 and 10..40 merge to 8..len; 0..3 stands alone; inverted and empty ranges drop.
        assert_eq!(root.start, 0);
        assert_eq!(root.end, doc.len());
        assert_inside(&root, &[(0, 3), (8, doc.len())], "merged ranges");

        // An all-empty list is the whole document, tree-sitter's convention.
        let mut whole = Stream::new(Lang::MarkdownInline);
        whole.set_included_ranges(&[(5, 5)]);
        whole.push(doc);
        assert_eq!(whole.root().unwrap().end, doc.len());
    }

    // ---------- error recovery ----------

    #[test]
    fn error_recovery_rust() {
        let mut s = Stream::new(Lang::Rust);
        s.push("fn main() { let x = ");
        let broken = s.root().expect("tree for the broken source");
        assert!(broken.has_error, "unfinished `let` should error");
        let err = find(&broken, "ERROR");
        assert!(!err.is_empty(), "an ERROR node is expected");

        // The header parsed before the error is what incremental reuse keeps.
        let header: Vec<(String, usize, usize)> = leaves_before(&broken, 11);

        s.push("1; }");
        let fixed = s.root().expect("tree for the fixed source");
        assert!(!fixed.has_error, "the finished function should be clean");
        assert!(find(&fixed, "ERROR").is_empty());
        assert_eq!(
            leaves_before(&fixed, 11),
            header,
            "the function header must be untouched by the append"
        );
        // It really is one function now, not an error node holding the pieces.
        let f = find(&fixed, "function_item");
        assert_eq!(f.len(), 1);
        assert_eq!((f[0].start, f[0].end), (0, 24));

        fn leaves_before(n: &Node, byte: usize) -> Vec<(String, usize, usize)> {
            let mut out = Vec::new();
            fn walk(n: &Node, byte: usize, out: &mut Vec<(String, usize, usize)>) {
                if n.end > byte {
                    return;
                }
                if n.children.is_empty() {
                    out.push((n.kind.clone(), n.start, n.end));
                }
                for c in &n.children {
                    walk(c, byte, out);
                }
            }
            walk(n, byte, &mut out);
            out
        }
    }

    #[test]
    fn unterminated_markdown_fence_settles_then_completes() {
        // tree-sitter-md produces no error here: CommonMark closes a fence at end of document.
        let mut s = Stream::new(Lang::Markdown);
        s.push("text\n\n```rust\nfn f() {}\n");
        let open = s.root().expect("tree");
        assert!(!open.has_error);
        let block = find(&open, "fenced_code_block");
        assert_eq!(block.len(), 1);
        assert_eq!(
            find(block[0], "fenced_code_block_delimiter").len(),
            1,
            "only the opening delimiter exists yet"
        );
        let content = find(block[0], "code_fence_content");
        assert_eq!(content.len(), 1);
        assert_eq!(content[0].end, 24, "content runs to the end of the text");

        // The earlier paragraph is recorded before the append, which must not move it.
        let para_before: Vec<(usize, usize)> = find(&open, "paragraph")
            .iter()
            .map(|n| (n.start, n.end))
            .collect();

        s.push("```\n");
        let closed = s.root().expect("tree after the closing fence");
        assert!(!closed.has_error);
        let block = find(&closed, "fenced_code_block");
        assert_eq!(block.len(), 1);
        assert_eq!(
            find(block[0], "fenced_code_block_delimiter").len(),
            2,
            "the closing delimiter arrived"
        );
        assert_eq!(
            find(&closed, "paragraph")
                .iter()
                .map(|n| (n.start, n.end))
                .collect::<Vec<_>>(),
            para_before,
            "the append must not disturb the blocks before it"
        );
    }

    // ---------- the rest of the API ----------

    #[test]
    fn root_is_none_before_the_first_push() {
        let mut s = Stream::new(Lang::Rust);
        assert!(s.root().is_none());
        assert!(s.captures("(identifier) @id").is_empty());
        assert_eq!(s.src(), "");
        assert_eq!(s.parse_calls(), 0);

        s.push("fn main() {}\n");
        assert!(s.root().is_some());
        assert_eq!(s.parse_calls(), 1);

        // An empty delta on a stream that already has a tree is a no-op.
        let before = s.root().unwrap();
        s.push("");
        assert_eq!(s.parse_calls(), 1);
        assert_eq!(s.root().unwrap(), before);
        assert_eq!(s.src(), "fn main() {}\n");
    }

    #[test]
    fn captures_come_back_as_plain_data_in_document_order() {
        let doc = "fn one() {}\nfn two() {}\n";
        let mut s = Stream::new(Lang::Rust);
        s.push(doc);
        let caps = s.captures("(identifier) @name");
        let got: Vec<(&str, &str)> = caps
            .iter()
            .map(|c| (c.name.as_str(), &doc[c.start..c.end]))
            .collect();
        assert_eq!(got, [("name", "one"), ("name", "two")]);

        // Cached: the same query twice is the same answer.
        assert_eq!(s.captures("(identifier) @name").len(), 2);
        // A query that does not compile is empty, not a panic.
        assert!(s.captures("(no_such_node) @x").is_empty());
        // The stream still works afterwards: the cache was invalidated, not poisoned.
        assert_eq!(s.captures("(identifier) @name").len(), 2);
    }

    #[test]
    fn captures_follow_the_growing_tree() {
        let mut s = Stream::new(Lang::Rust);
        s.push("fn one() {}\n");
        assert_eq!(s.captures("(identifier) @name").len(), 1);
        s.push("fn two() {}\n");
        let caps = s.captures("(identifier) @name");
        assert_eq!(caps.len(), 2);
        assert_eq!(&s.src()[caps[1].start..caps[1].end], "two");
    }

    // ---------- the measurement ----------

    fn median_p95(mut ns: Vec<u128>) -> (u128, u128) {
        ns.sort_unstable();
        let med = ns[ns.len() / 2];
        let p95 = ns[(ns.len() * 95 / 100).min(ns.len() - 1)];
        (med, p95)
    }

    fn report(label: &str, times: &[u128]) -> ((u128, u128), (u128, u128)) {
        let first = median_p95(times[..100].to_vec());
        let last = median_p95(times[times.len() - 100..].to_vec());
        println!(
            "{label:<22} pushes={:<5} | first100 med={:>8.1} µs p95={:>8.1} µs | last100 med={:>8.1} µs p95={:>8.1} µs | total={:>8.1} ms",
            times.len(),
            first.0 as f64 / 1e3,
            first.1 as f64 / 1e3,
            last.0 as f64 / 1e3,
            last.1 as f64 / 1e3,
            times.iter().sum::<u128>() as f64 / 1e6,
        );
        (first, last)
    }

    fn timed_pushes(s: &mut Stream, doc: &str, n: usize, seed: u64) -> Vec<u128> {
        let cuts = cut_points(doc, n, &mut Rng(seed));
        let mut times = Vec::with_capacity(cuts.len());
        let mut at = 0;
        for &cut in &cuts {
            if cut <= at {
                continue;
            }
            let t = Instant::now();
            s.push(&doc[at..cut]);
            times.push(t.elapsed().as_nanos());
            at = cut;
        }
        assert_eq!(s.src(), doc);
        assert_eq!(s.parse_calls() as usize, times.len(), "one parse per push");
        times
    }

    fn one_shot(lang: Lang, doc: &str) -> u128 {
        let mut s = Stream::new(lang);
        let t = Instant::now();
        s.push(doc);
        t.elapsed().as_nanos()
    }

    fn one_shot_median(lang: Lang, doc: &str, n: usize) -> u128 {
        let mut times: Vec<u128> = (0..n).map(|_| one_shot(lang, doc)).collect();
        times.sort_unstable();
        times[times.len() / 2]
    }

    /// One measurement of (a late push, a full parse) for `lang`. Both sides are medians, and they
    /// are taken in the same breath: a stall that lands on one phase and not the other moves the
    /// ratio even though neither number is the code's.
    fn push_against_reparse(lang: Lang, doc: &str, pushes: usize) -> (u128, u128) {
        let mut s = Stream::new(lang);
        let times = timed_pushes(&mut s, doc, pushes, 0x1111_2222_3333_4444);
        let (_, last) = report(&format!("{lang:?} (block)"), &times);
        let full = one_shot_median(lang, doc, 5);
        (last.0, full)
    }

    #[test]
    fn an_incremental_push_beats_a_full_reparse() {
        // Rust: reuse works, so the last pushes stay far below a full parse.
        let doc = big_rust();
        let (last, full) =
            crate::timing::best_ratio(3, || push_against_reparse(Lang::Rust, &doc, 400));
        println!(
            "rust: one-shot full parse of {} KB = {:.1} µs",
            doc.len() / 1000,
            full as f64 / 1e3
        );
        assert!(
            last * 4 < full,
            "a late push should cost well under a full parse: median={last} ns full={full} ns"
        );

        // Markdown refuses reuse, so the honest assertion is weaker (see the ignored `per_push_cost_stays_flat`).
        let doc = md_doc();
        let (last, full) =
            crate::timing::best_ratio(3, || push_against_reparse(Lang::Markdown, &doc, 200));
        println!(
            "markdown: one-shot full parse of {} KB = {:.1} µs",
            doc.len() / 1000,
            full as f64 / 1e3
        );
        assert!(
            last * 2 < full * 3,
            "an append should not cost more than re-parsing the document: median={last} ns full={full} ns"
        );
    }

    #[test]
    fn append_cost_is_currently_linear_in_the_document() {
        let doc = big_md();
        let mut per_push = Vec::new();
        for frac in [10usize, 40] {
            let n = snap(&doc, doc.len() * frac / 100);
            let mut s = Stream::new(Lang::Markdown);
            // Build to size `n` untimed, then time 64-byte appends.
            s.push(&doc[..n]);
            let mut times = Vec::new();
            let mut at = n;
            while at + 64 <= doc.len() && times.len() < 100 {
                let t = Instant::now();
                s.push(&doc[at..at + 64]);
                times.push(t.elapsed().as_nanos());
                at += 64;
            }
            // The LEAST contended sample, not the median: the claim here is that the cost grows
            // with the document, and contention only ever inflates a sample — so a median measures
            // how busy the box was while the small side ran, which is how the gate read 1.16x for
            // work that is 1.5x-plus on a quiet one.
            times.sort_unstable();
            let med = times[0];
            println!(
                "markdown doc={n} B: 64 B append min={:.1} µs (median {:.1} µs)",
                med as f64 / 1e3,
                times[times.len() / 2] as f64 / 1e3
            );
            per_push.push(med);
        }
        let (small, big) = (per_push[0], per_push[1]);
        assert!(
            big > small + small / 2,
            "appends are expected to cost more as the document grows ({small} ns at 10%, {big} ns at 40%) — \
             if this fails, tree-sitter or the grammar got better and the note on `Stream` wants updating"
        );
    }

    /// The stronger criterion at full size: a ~100 KB document in 1,000
    #[test]
    #[ignore = "slow (~40 s in release); documented failure, run explicitly"]
    fn per_push_cost_stays_flat() {
        for (label, lang, doc) in [
            ("markdown (block)", Lang::Markdown, big_md()),
            ("rust (block)", Lang::Rust, big_rust()),
        ] {
            assert!(doc.len() >= 90_000, "{label}: {} bytes", doc.len());
            let mut s = Stream::new(lang);
            let times = timed_pushes(&mut s, &doc, 1000, 0x9e37_79b9_7f4a_7c15);
            let (first, last) = report(label, &times);
            assert!(
                last.1 < 5 * first.0.max(1),
                "{label}: per-push cost is not flat — p95(last 100)={} ns >= 5 × median(first 100)={} ns",
                last.1,
                first.0
            );
        }
    }

    #[test]
    #[ignore = "slow (~30 s in release); documented failure, run explicitly"]
    fn inline_pass_cost_stays_flat() {
        let doc = big_md();
        let mut block = Stream::new(Lang::Markdown);
        let mut inline = Stream::new(Lang::MarkdownInline);
        let cuts = cut_points(&doc, 1000, &mut Rng(0x2545_f491_4f6c_dd1d));
        let mut times = Vec::with_capacity(cuts.len());
        let mut at = 0;
        for &cut in &cuts {
            if cut <= at {
                continue;
            }
            let delta = &doc[at..cut];
            let t = Instant::now();
            block.push(delta);
            let ranges = inline_ranges(&block.root().expect("block tree"));
            inline.set_included_ranges(&ranges);
            inline.push(delta);
            times.push(t.elapsed().as_nanos());
            at = cut;
        }
        let (first, last) = report("two-pass pipeline", &times);
        assert!(
            last.1 < 5 * first.0.max(1),
            "two-pass pipeline: per-push cost is not flat — p95(last 100)={} ns >= 5 × median(first 100)={} ns",
            last.1,
            first.0
        );

        // And the result is still right, not just fast.
        let ranges = inline_ranges(&block.root().unwrap());
        let root = inline.root().expect("inline tree");
        assert_inside(&root, &ranges, "two-pass final tree");
        assert!(!find(&root, "strong_emphasis").is_empty());
    }
}

#[cfg(test)]
mod token_tests {
    use super::*;

    #[test]
    fn a_token_names_a_language_and_a_miss_is_none() {
        assert_eq!(Lang::from_token("rust"), Some(Lang::Rust));
        assert_eq!(Lang::from_token("RUST"), Some(Lang::Rust));
        assert_eq!(Lang::from_token("tsx"), Some(Lang::Tsx));
        assert_eq!(Lang::from_token("ts"), Some(Lang::TypeScript));
        assert_eq!(Lang::from_token("sh"), Some(Lang::Bash));
        assert_eq!(Lang::from_token("python3"), Some(Lang::Python));
        for token in ["cpp", "c++", "C++", "cc", "cxx", "hpp", "hh", "hxx"] {
            assert_eq!(Lang::from_token(token), Some(Lang::Cpp), "{token:?}");
        }
        assert_eq!(Lang::from_token("aql"), Some(Lang::Aql));
        assert_eq!(Lang::from_token("AQL"), Some(Lang::Aql));
        for token in ["cs", "csharp", "c#", "C#"] {
            assert_eq!(Lang::from_token(token), Some(Lang::CSharp), "{token:?}");
        }
        assert_eq!(Lang::from_token("swift"), Some(Lang::Swift));
        for token in ["scala", "sc"] {
            assert_eq!(Lang::from_token(token), Some(Lang::Scala), "{token:?}");
        }
        for token in ["powershell", "pwsh", "ps1"] {
            assert_eq!(Lang::from_token(token), Some(Lang::PowerShell), "{token:?}");
        }
        for token in ["elixir", "ex", "exs"] {
            assert_eq!(Lang::from_token(token), Some(Lang::Elixir), "{token:?}");
        }
        for token in ["kotlin", "kt", "kts"] {
            assert_eq!(Lang::from_token(token), Some(Lang::Kotlin), "{token:?}");
        }
        for token in ["haskell", "hs"] {
            assert_eq!(Lang::from_token(token), Some(Lang::Haskell), "{token:?}");
        }
        for token in ["hcl", "terraform", "tf"] {
            assert_eq!(Lang::from_token(token), Some(Lang::Hcl), "{token:?}");
        }
        assert_eq!(Lang::from_token("nix"), Some(Lang::Nix));
        for token in ["solidity", "sol"] {
            assert_eq!(Lang::from_token(token), Some(Lang::Solidity), "{token:?}");
        }
        for token in ["zig", "ZIG"] {
            assert_eq!(Lang::from_token(token), Some(Lang::Zig), "{token:?}");
        }
        for token in ["r", "R"] {
            assert_eq!(Lang::from_token(token), Some(Lang::R), "{token:?}");
        }
        assert_eq!(Lang::from_token("dart"), Some(Lang::Dart));
        for token in ["ocaml", "ml", "mli"] {
            assert_eq!(Lang::from_token(token), Some(Lang::Ocaml), "{token:?}");
        }
        for token in ["objc", "objective-c", "objectivec"] {
            assert_eq!(Lang::from_token(token), Some(Lang::Objc), "{token:?}");
        }
        for (token, lang) in [
            ("proto", Lang::Protobuf),
            ("protobuf", Lang::Protobuf),
            ("Proto", Lang::Protobuf),
            ("xml", Lang::Xml),
            ("XML", Lang::Xml),
            ("cmake", Lang::Cmake),
            ("regex", Lang::Regex),
            ("regexp", Lang::Regex),
            ("julia", Lang::Julia),
            ("jl", Lang::Julia),
            ("erlang", Lang::Erlang),
            ("erl", Lang::Erlang),
            ("graphql", Lang::Graphql),
            ("gql", Lang::Graphql),
            ("openscad", Lang::OpenScad),
            ("scad", Lang::OpenScad),
            ("OpenSCAD", Lang::OpenScad),
        ] {
            assert_eq!(Lang::from_token(token), Some(lang), "{token:?}");
        }
        // XML left the HTML arm when its own grammar arrived; the HTML spellings stayed.
        for token in ["html", "htm", "xhtml", "svg"] {
            assert_eq!(Lang::from_token(token), Some(Lang::Html), "{token:?}");
        }
        assert_eq!(Lang::from_token("c"), Some(Lang::C));
        assert_eq!(Lang::from_token("diff"), Some(Lang::Diff));
        assert_eq!(Lang::from_token("elisp"), Some(Lang::Elisp));
        // An info string may carry a title or options after the language.
        assert_eq!(Lang::from_token("rust,ignore"), Some(Lang::Rust));
        assert_eq!(Lang::from_token("python title=\"x\""), Some(Lang::Python));
        assert_eq!(Lang::from_token("  yaml  "), Some(Lang::Yaml));
        // A language rano has no grammar for is not guessed at.
        for miss in ["text", "console", "output", "", "  ", "brainfuck"] {
            assert_eq!(Lang::from_token(miss), None, "{miss:?}");
        }
    }

    #[test]
    fn the_token_table_is_not_the_extension_table() {
        assert_eq!(detect(Some(Path::new("x.mk")), None), Some(Lang::Make));
        assert_eq!(Lang::from_token("mk"), None);
        assert_eq!(Lang::from_token("make"), Some(Lang::Make));
        assert_eq!(Lang::from_token("makefile"), Some(Lang::Make));
        // And the other way: `console` is a fence people write and not an extension.
        assert_eq!(Lang::from_token("console"), None);
        assert_eq!(detect(Some(Path::new("x.console")), None), None);
    }
}

#[cfg(test)]
mod stream_spans_tests {
    use super::*;

    #[test]
    fn a_growing_stream_ends_at_the_same_spans() {
        let src = "fn main() {\n    let xs: Vec<u32> = (0..5).collect();\n}\n";
        let mut grown = Stream::new(Lang::Rust);
        for chunk in src.as_bytes().chunks(7) {
            grown.push(std::str::from_utf8(chunk).unwrap());
        }
        let mut whole = Stream::new(Lang::Rust);
        whole.push(src);
        assert_eq!(grown.spans(), whole.spans());
        assert!(!whole.spans().is_empty(), "nothing was captured");
    }

    #[test]
    fn the_spans_cover_the_tokens_where_they_are() {
        let src = "fn main() {\n    let n = 1;\n}\n";
        let mut stream = Stream::new(Lang::Rust);
        stream.push(src);
        let spans = stream.spans();
        let on = |row: usize, text: &str| {
            let line = src.split('\n').nth(row).unwrap();
            line.find(text).unwrap()
        };
        // `fn` is on row 0 at char 0, and something captured it.
        assert!(
            spans
                .iter()
                .any(|s| s.row == 0 && s.start == 0 && s.end == 2),
            "`fn` is not covered: {spans:?}"
        );
        // `let` is on row 1, after the indent.
        let col = on(1, "let");
        assert!(
            spans
                .iter()
                .any(|s| s.row == 1 && s.start == col && s.end == col + 3),
            "`let` is not covered at {col}: {spans:?}"
        );
        // Nothing on an empty last row, and no row index out of range.
        assert!(spans.iter().all(|s| s.row < 4), "{spans:?}");
    }

    #[test]
    fn columns_are_characters_not_bytes() {
        let src = "fn main() {\n    let s = \"日本語\";\n}\n";
        let mut stream = Stream::new(Lang::Rust);
        stream.push(src);
        let spans = stream.spans();
        let line = src.split('\n').nth(1).unwrap();
        let chars = line.chars().count();
        assert_eq!(chars, 18, "the fixture's own arithmetic");
        assert!(
            line.len() > chars,
            "the fixture must have a byte/char split"
        );
        let string = spans
            .iter()
            .find(|s| s.row == 1 && s.name == "string")
            .unwrap_or_else(|| panic!("no string span: {spans:?}"));
        assert_eq!((string.start, string.end), (12, 17), "{string:?}");
        // As byte offsets they would be 12 and 23 — the second is past the line, which
        assert!(
            spans.iter().all(|s| s.row != 1 || s.end <= chars),
            "{spans:?}"
        );
    }

    #[test]
    fn an_empty_stream_has_no_spans() {
        let mut stream = Stream::new(Lang::Rust);
        assert!(stream.spans().is_empty());
        stream.push("");
        assert!(stream.spans().is_empty());
    }

    #[test]
    fn every_language_highlighted_from_a_stream_colours_something() {
        // A snippet per grammar that the grammar is certain to capture something in.
        let sample = "let x = 1; // c\n";
        for (token, expect_in) in [
            ("rust", "let"),
            ("python", "def"),
            ("javascript", "const"),
            ("typescript", "const"),
            ("tsx", "const"),
            ("go", "func"),
            ("c", "int"),
            ("cpp", "class"),
            ("aql", "FOR"),
            ("csharp", "class"),
            ("swift", "func"),
            ("scala", "def"),
            ("powershell", "function"),
            ("elixir", "defmodule"),
            ("kotlin", "fun"),
            ("haskell", "main"),
            ("hcl", "resource"),
            ("nix", "let"),
            ("solidity", "contract"),
            ("zig", "const"),
            ("r", "<-"),
            ("dart", "class"),
            ("ocaml", "let"),
            ("objc", "@interface"),
            ("proto", "message"),
            ("xml", "xml"),
            ("cmake", "add_executable"),
            ("regex", "a"),
            ("julia", "const"),
            ("erlang", "module"),
            ("graphql", "type"),
            ("openscad", "cube"),
            ("bash", "echo"),
            ("json", "a"),
            ("yaml", "a"),
            ("toml", "a"),
            ("html", "p"),
            ("css", "a"),
            ("lua", "local"),
            ("ruby", "def"),
            ("php", "echo"),
            ("java", "int"),
            ("sql", "select"),
            ("diff", "---"),
            ("markdown", "#"),
        ] {
            let lang = Lang::from_token(token).unwrap_or_else(|| panic!("{token}"));
            let src = match token {
                "python" => "def f():\n    pass\n",
                "javascript" | "typescript" | "tsx" => "const x = 1;\n",
                "go" => "func main() {}\n",
                "c" | "java" => "int main() {}\n",
                "cpp" => "class A {};\n",
                "aql" => "FOR x IN coll RETURN x\n",
                "csharp" => "class A {}\n",
                "swift" => "func f() {}\n",
                "scala" => "def f = 1\n",
                "powershell" => "function f {}\n",
                "elixir" => "defmodule A do\nend\n",
                "kotlin" => "fun main() {}\n",
                "haskell" => "main = putStrLn \"hi\"\n",
                "hcl" => "resource \"a\" \"b\" {}\n",
                "nix" => "let a = 1; in a\n",
                "solidity" => "contract A {}\n",
                "zig" => "const x = 1;\n",
                "r" => "x <- 1\n",
                "dart" => "class A {}\n",
                "ocaml" => "let x = 1\n",
                "objc" => "@interface A\n@end\n",
                "proto" => "message A {}\n",
                "xml" => "<?xml version=\"1.0\"?>\n<a/>\n",
                "cmake" => "add_executable(main main.c)\n",
                "regex" => "[a-z]+\n",
                "julia" => "const x = 1\n",
                "erlang" => "-module(demo).\n",
                "graphql" => "type Query {\n  hello: String\n}\n",
                "openscad" => "cube(10);\n",
                "bash" => "echo hi\n",
                "json" => "{\"a\": 1}\n",
                "yaml" => "a: 1\n",
                "toml" => "a = 1\n",
                "html" => "<p>a</p>\n",
                "css" => "a { color: red; }\n",
                "lua" => "local x = 1\n",
                "ruby" => "def f\nend\n",
                "php" => "<?php echo 1;\n",
                "sql" => "select 1;\n",
                "diff" => "--- a\n+++ b\n",
                "markdown" => "# a\n",
                _ => sample,
            };
            let mut stream = Stream::new(lang);
            stream.push(src);
            let spans = stream.spans();
            assert!(!spans.is_empty(), "{token} captured nothing from {src:?}");
            let covered = |probe: &str| {
                src.lines().enumerate().any(|(row, line)| {
                    line.find(probe).is_some_and(|col| {
                        let col = line[..col].chars().count();
                        spans.iter().any(|s| {
                            s.row == row && s.start <= col && s.end >= col + probe.chars().count()
                        })
                    })
                })
            };
            assert!(
                covered(expect_in),
                "{token}: `{expect_in}` is not covered: {spans:?}"
            );
        }
    }

    /// Whether a push stays within a frame's budget at fence sizes. Ignored, slow; run with
    #[test]
    #[ignore]
    fn a_per_push_cost_is_a_frames_budget() {
        for lang in [Lang::Rust, Lang::Markdown] {
            let body = match lang {
                Lang::Markdown => "## heading\n\nsome prose with `code` in it\n\n",
                _ => "fn f() {\n    let n = 1;\n}\n\n",
            };
            let doc: String = body.repeat(200); // ~10 KB
            let tokens: Vec<&str> = doc.split_inclusive(' ').collect();
            let mut stream = Stream::new(lang);
            let mut first = std::time::Duration::ZERO;
            let mut last = std::time::Duration::ZERO;
            let per = tokens.len() / 10;
            for (i, t) in tokens.iter().enumerate() {
                let t0 = std::time::Instant::now();
                stream.push(t);
                let _ = stream.spans();
                let dt = t0.elapsed();
                if i < per {
                    first += dt;
                }
                if i >= tokens.len() - per {
                    last += dt;
                }
            }
            let early_us = first.as_secs_f64() * 1e6 / per as f64;
            let late_us = last.as_secs_f64() * 1e6 / per as f64;
            eprintln!(
                "{lang:?}: {} bytes, {} pushes; per-push early {early_us:.1} us, late {late_us:.1} us",
                doc.len(),
                tokens.len(),
            );
            assert!(
                last > first,
                "{lang:?}: a longer text must cost more per push"
            );
            assert!(
                late_us < 10_000.0,
                "{lang:?}: a push cost a millisecond or more"
            );
        }
    }

    /// The walk itself, without the push: what a renderer pays to repaint a settled
    #[test]
    #[ignore]
    fn a_settled_walk_is_cheap_enough_to_repaint() {
        for (name, doc) in [
            ("700 lines", "let n = 1;\n".repeat(700)),
            ("1 line", format!("let n = 1;{}\n", " ".repeat(9_000))),
        ] {
            let mut stream = Stream::new(Lang::Rust);
            stream.push(&doc);
            let t = std::time::Instant::now();
            let rounds = 50;
            for _ in 0..rounds {
                let _ = stream.spans();
            }
            eprintln!(
                "{name}: {} bytes, {:.0} us per walk",
                doc.len(),
                t.elapsed().as_secs_f64() * 1e6 / rounds as f64
            );
        }
    }
}

#[cfg(test)]
mod name_tests {
    use super::*;

    #[test]
    fn every_name_is_a_token_the_table_knows() {
        for lang in [
            Lang::Rust,
            Lang::Go,
            Lang::Bash,
            Lang::Python,
            Lang::C,
            Lang::Cpp,
            Lang::Json,
            Lang::CommonLisp,
            Lang::JavaScript,
            Lang::TypeScript,
            Lang::Tsx,
            Lang::Toml,
            Lang::Yaml,
            Lang::Html,
            Lang::Css,
            Lang::Lua,
            Lang::Ruby,
            Lang::Php,
            Lang::Java,
            Lang::Make,
            Lang::Dockerfile,
            Lang::Ini,
            Lang::Diff,
            Lang::Elisp,
            Lang::Scheme,
            Lang::Sql,
            Lang::Clojure,
            Lang::Aql,
            Lang::CSharp,
            Lang::Swift,
            Lang::Scala,
            Lang::PowerShell,
            Lang::Elixir,
            Lang::Kotlin,
            Lang::Haskell,
            Lang::Hcl,
            Lang::Nix,
            Lang::Solidity,
            Lang::Zig,
            Lang::R,
            Lang::Dart,
            Lang::Ocaml,
            Lang::Objc,
            Lang::Protobuf,
            Lang::Xml,
            Lang::Cmake,
            Lang::Regex,
            Lang::Julia,
            Lang::Erlang,
            Lang::Graphql,
            Lang::OpenScad,
        ] {
            let name = lang.name();
            assert_eq!(
                Lang::from_token(name),
                Some(lang),
                "{name} does not name {lang:?}"
            );
        }
        // `MarkdownInline` is named too, driven by rano's own two-pass consumer.
        assert_eq!(Lang::Markdown.name(), "markdown");
        assert_eq!(Lang::MarkdownInline.name(), "markdown-inline");
        assert_eq!(Lang::from_token("markdown-inline"), None);
    }
}

#[cfg(test)]
mod node_shape_tests {
    use super::*;

    #[test]
    fn a_child_knows_its_field() {
        let mut stream = Stream::new(Lang::Rust);
        stream.push("fn main() { let n = 1; }\n");
        let root = stream.root().unwrap();
        // `function_item` has a `name` field, and the name is an identifier.
        fn find<'a>(n: &'a Node, kind: &str) -> Option<&'a Node> {
            if n.kind == kind {
                return Some(n);
            }
            n.children.iter().find_map(|c| find(c, kind))
        }
        let f = find(&root, "function_item").expect("a function_item");
        let name = f
            .children
            .iter()
            .find(|c| c.field.as_deref() == Some("name"))
            .expect("a child in the `name` field");
        assert_eq!(name.kind, "identifier");
        assert_eq!(name.start, 3, "the name is `main` at byte 3");
        // And the field is a name, not a kind: the parentheses are children too.
        assert!(
            f.children.iter().any(|c| c.field.is_none()),
            "{:#?}",
            f.children
        );

        // The root is under no field.
        assert_eq!(root.field, None);
    }

    #[test]
    fn a_node_carries_its_position() {
        let mut stream = Stream::new(Lang::Rust);
        stream.push("fn main() {\n    let n = 1;\n}\n");
        let root = stream.root().unwrap();
        fn find<'a>(n: &'a Node, kind: &str) -> Option<&'a Node> {
            if n.kind == kind {
                return Some(n);
            }
            n.children.iter().find_map(|c| find(c, kind))
        }
        let n = find(&root, "integer_literal").expect("the 1");
        assert_eq!(n.start_point.row, 1, "second line");
        assert_eq!(
            n.start_point.column, 12,
            "byte column, after four spaces of indent"
        );
        assert_eq!(n.end_point.column, 13);
        // And rano's Point round-trips into tree-sitter's, which is what a parser needs.
        let ts: tree_sitter::Point = n.start_point.into();
        assert_eq!(ts.row, 1);
    }

    #[test]
    fn a_column_is_bytes_not_characters() {
        let mut stream = Stream::new(Lang::Rust);
        stream.push("// 日本語\nlet n = 1;\n");
        let root = stream.root().unwrap();
        fn find<'a>(n: &'a Node, kind: &str) -> Option<&'a Node> {
            if n.kind == kind {
                return Some(n);
            }
            n.children.iter().find_map(|c| find(c, kind))
        }
        let n = find(&root, "integer_literal").expect("the 1");
        let line_start = "// 日本語\n".len();
        assert_eq!(
            n.start,
            line_start + 8,
            "the byte offset is the source of truth"
        );
        assert_eq!(n.start_point.row, 1);
        assert_eq!(n.start_point.column, 8, "bytes into the second line");
    }
}

#[cfg(test)]
mod node_equality_tests {
    use super::*;

    #[test]
    fn equality_is_the_value_and_not_the_identity() {
        let src = "fn main() {\n    let n = 1;\n}\n";
        let mut a = Stream::new(Lang::Rust);
        a.push(src);
        let mut b = Stream::new(Lang::Rust);
        b.push(src);
        let (ta, tb) = (a.root().unwrap(), b.root().unwrap());
        assert_eq!(ta, tb, "the same text is the same tree");
        // The identity is still available, and it is *not* the value.
        assert_ne!(ta.id, tb.id, "two parses have different node ids");
        assert_ne!(ta, {
            let mut c = Stream::new(Lang::Rust);
            c.push("fn other() {}\n");
            c.root().unwrap()
        });
    }
}

#[cfg(test)]
mod query_cache_tests {
    use super::*;

    #[test]
    fn a_query_is_compiled_once_and_shared() {
        let a = highlight_query(Lang::Rust).expect("rust has a query");
        let b = highlight_query(Lang::Rust).expect("still");
        assert!(Arc::ptr_eq(&a, &b), "the second call recompiled");

        // A different language is a different query.
        let other = highlight_query(Lang::Python).expect("python has a query");
        assert!(!Arc::ptr_eq(&a, &other));

        // `None` is cached too, so a failed compile is not retried.
        assert!(highlight_query(Lang::Rust).is_some());
    }

    #[test]
    fn both_consumers_share_the_one_query() {
        // The observable agreement of spans and classes over one query is the only outside view.
        let src = "fn main() {\n    let n = 1;\n}\n";
        let mut stream = Stream::new(Lang::Rust);
        stream.push(src);
        let spans = stream.spans();
        let mut hl = Highlighter::new();
        let classes = hl.classes(src, Lang::Rust);
        // Every span's characters are covered in the grid by the same capture name.
        for s in &spans {
            let row = &classes[s.row];
            for col in s.start..s.end {
                assert_eq!(
                    row.get(col).and_then(|c| c.as_deref()),
                    Some(s.name.as_str()),
                    "row {} col {col} disagrees between spans and classes",
                    s.row
                );
            }
        }
    }

    /// The measurement the fix was made against; timing is not an assertion.
    #[test]
    #[ignore]
    fn the_first_use_of_a_language_pays_and_the_rest_do_not() {
        for (name, lang, body) in [
            ("rust", Lang::Rust, "fn main() {\n    let n = 1;\n}\n"),
            ("tsx", Lang::Tsx, "const A = () => <div>hi</div>;\n"),
            ("diff", Lang::Diff, "--- a\n+++ b\n"),
        ] {
            let mut first = std::time::Duration::ZERO;
            let mut rest = std::time::Duration::ZERO;
            let rounds = 40;
            for i in 0..rounds {
                let t = std::time::Instant::now();
                let mut s = Stream::new(lang);
                s.push(body);
                let _ = s.spans();
                if i == 0 {
                    first = t.elapsed();
                } else {
                    rest += t.elapsed();
                }
            }
            eprintln!(
                "{name:<5} first {:>8.1} us, each after {:>6.1} us",
                first.as_secs_f64() * 1e6,
                rest.as_secs_f64() * 1e6 / (rounds - 1) as f64
            );
        }
    }
}

#[cfg(test)]
mod markdown_tests {
    use super::*;
    use std::time::Instant;

    /// The two sizes, measured in the same loop and reduced to the least contended sample of each.
    ///
    /// Contention only ever inflates a sample, so the smallest is the one closest to what the code
    /// costs — and taking an average of three let a loaded gate report 11.6× for work that is 4.0×
    /// idle, which reads as quadratic code. The sizes alternate so a stall lands on both sides
    /// rather than on the one being measured when it arrived.
    fn refresh_pair(small: &Buffer, big: &Buffer) -> (f64, f64) {
        let mut hl = Highlighter::new();
        hl.refresh(small); // warm the query and the tree
        hl.refresh(big);
        let once = |hl: &mut Highlighter, buf: &Buffer| {
            let t = Instant::now();
            hl.refresh(buf);
            t.elapsed().as_secs_f64()
        };
        let (mut a, mut b) = (f64::MAX, f64::MAX);
        for _ in 0..5 {
            a = a.min(once(&mut hl, small));
            b = b.min(once(&mut hl, big));
        }
        (a, b)
    }

    #[test]
    fn the_markdown_two_pass_is_linear_in_the_document() {
        let build = |paras: usize| {
            let mut src = String::new();
            for i in 0..paras {
                src.push_str(&format!(
                    "Paragraph {i} with **bold** and `code` and a [link](http://x/{i}).\n\n"
                ));
            }
            let mut buf = Buffer::new();
            buf.set_rows(src.lines().map(|l| l.chars().collect()).collect());
            buf.name = Some(std::path::PathBuf::from("x.md"));
            buf
        };
        let small = build(300);
        let big = build(1_200);
        assert!(big.row_count() == small.row_count() * 4);
        let (a, b) = refresh_pair(&small, &big);
        println!(
            "markdown refresh: {:.1} ms at {} lines, {:.1} ms at {} lines ({:.1}× for 4×)",
            a * 1e3,
            small.row_count(),
            b * 1e3,
            big.row_count(),
            b / a
        );
        // 4× the document: quadratic would be 16×, so a bound of 8× separates them widely — and
        // with the least contended sample of each, 8× now means the shape of the work rather than
        // the mood of the machine.
        assert!(
            b < a * 8.0,
            "the two-pass highlight looks quadratic: {a:.4} s → {b:.4} s for 4× the text"
        );
    }

    fn assert_pass_is_per_node(src: &str) {
        let mut parser = Parser::new();
        parser.set_language(&Lang::Markdown.language()).unwrap();
        let block = parser.parse(src.as_bytes(), None).unwrap();
        let groups = markdown_inline_node_ranges(&block);
        assert!(!groups.is_empty(), "the fixture has no inline content");
        // Within a group: sorted and disjoint (tree-sitter's own rule).
        for (i, g) in groups.iter().enumerate() {
            assert!(g.windows(2).all(|w| w[0].1 <= w[1].0), "group {i}: {g:?}");
        }
        let mut hl = Highlighter::new();
        // What each parse was handed: its own node's bytes and the row base.
        let mut parsed: Vec<(usize, usize)> = Vec::new();
        let mut bases: Vec<usize> = Vec::new();
        hl.markdown_inline_pass(src, &block, |slice, base_row, _tree, _q| {
            parsed.push((slice.len(), 0));
            bases.push(base_row);
        });
        assert_eq!(
            parsed.len(),
            groups.len(),
            "one parse per node, no more and no fewer"
        );
        // No parse is handed more than its own node: the whole source is quadratic.
        let line_starts = {
            let mut v = vec![0usize];
            for (i, b) in src.bytes().enumerate() {
                if b == b'\n' {
                    v.push(i + 1);
                }
            }
            v
        };
        // The slice is grown to whole rows, so allow slack to the node's last row.
        for (i, g) in groups.iter().enumerate() {
            let span = g.last().unwrap().1 - g.first().unwrap().0;
            // The same upper bound the pass uses: the row after the node's last.
            let row_of = |b: usize| line_starts.partition_point(|&o| o <= b).saturating_sub(1);
            let row_end = line_starts
                .get(row_of(g.last().unwrap().1.saturating_sub(1)) + 1)
                .copied()
                .unwrap_or(src.len())
                .max(g.last().unwrap().1);
            // The slice starts at the node's first row, not at the node.
            let allowed = row_end - line_starts[row_of(g.first().unwrap().0)];
            assert!(
                parsed[i].0 <= allowed,
                "parse {i} was handed {} bytes for a node of {span} (allowed {allowed})",
                parsed[i].0
            );
        }
        // Rows ascend, starting at the document's first row.
        assert!(
            bases.windows(2).all(|w| w[0] <= w[1]),
            "row bases: {bases:?}"
        );
        // And the flattened helper agrees with the groups.
        let flat = markdown_inline_ranges(&block);
        assert_eq!(flat.len(), groups.iter().map(|g| g.len()).sum::<usize>());
        assert!(
            flat.windows(2).all(|w| w[0].1 <= w[1].0),
            "flattened: {flat:?}"
        );
    }

    #[test]
    fn the_inline_pass_parses_one_node_at_a_time() {
        assert_pass_is_per_node(
            "# H\n\nfirst `code` here\n\nsecond **bold** here\n\n| a | b |\n| - | - |\n| 1 | 2 |\n",
        );
        assert_pass_is_per_node(
            "Para one ends with a lone backtick `\n\nanother `code` span here.\n\n` ```console ` and done.\n",
        );
    }

    fn corpus() -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/markdown-corpus.md");
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    fn fence_at(line: &str) -> bool {
        let mut s = line.trim_start();
        loop {
            let t = s.strip_prefix('>').map(str::trim_start).unwrap_or(s);
            let t = t
                .strip_prefix("- ")
                .or_else(|| t.strip_prefix("* "))
                .or_else(|| t.strip_prefix("+ "))
                .map(str::trim_start)
                .unwrap_or(t);
            if t == s {
                break;
            }
            s = t;
        }
        s.starts_with("```") || s.starts_with("~~~")
    }

    fn assert_no_runaway_code_span(src: &str) {
        let mut hl = Highlighter::new();
        let grid = hl.classes(src, Lang::Markdown);
        let mut in_fence = false;
        for (r, line) in src.split('\n').enumerate() {
            let Some(row) = grid.get(r) else { continue };
            let was_in_fence = in_fence;
            if fence_at(line) {
                in_fence = !in_fence;
            }
            let len = line.chars().count();
            if len < 4 {
                continue;
            }
            let literal = row
                .iter()
                .filter(|c| c.as_deref() == Some("text.literal"))
                .count();
            let in_code = was_in_fence || in_fence || line.starts_with("    ");
            assert!(
                literal < len || in_code,
                "row {r} is entirely a code span outside any code block: {:?}",
                &line[..line.len().min(50)]
            );
        }
    }

    #[test]
    fn a_real_document_has_no_runaway_code_span() {
        let src = corpus();
        assert!(
            src.lines().count() > 100,
            "the corpus should be a substantial document, got {} lines",
            src.lines().count()
        );
        assert_pass_is_per_node(&src);
        assert_no_runaway_code_span(&src);
    }

    #[test]
    fn a_fence_inside_a_blockquote_is_a_fence() {
        let src = "\
> **What this pins.** A quoted block, with a fenced log inside it:
>
> ```
> test a_take_back_drops_the_issuing_heads_queued_prompts_only ... ok
> test a_take_back_does_not_drop_a_prompt_sent_after_it ... FAILED
> ```
>
> and prose after the quoted fence, which is not code.
";
        let quoted_fence = src
            .split('\n')
            .find(|l| l.contains("```"))
            .expect("a fence");
        assert!(
            fence_at(quoted_fence),
            "a fence inside a blockquote is still a fence: {quoted_fence:?}"
        );
        // The check a `trim_start`-only tracker would have made must miss it.
        assert!(
            !quoted_fence.trim_start().starts_with("```"),
            "the naff check this replaced would have missed it"
        );
        assert_no_runaway_code_span(src);
    }

    #[test]
    fn classes_sees_the_inline_constructs_too() {
        // The embedder's view must agree with the editor's: both run the two passes.
        let mut hl = Highlighter::new();
        let grid = hl.classes(DOC, Lang::Markdown);
        let name_at = |row: usize, text: &str, off: usize| {
            let col = DOC.split('\n').nth(row).unwrap().find(text).unwrap() + off;
            grid.get(row).and_then(|r| r.get(col)).cloned().flatten()
        };
        assert_eq!(name_at(2, "**bold**", 2).as_deref(), Some("text.strong"));
        assert_eq!(name_at(2, "`code`", 1).as_deref(), Some("text.literal"));
        assert_eq!(name_at(2, "*it*", 1).as_deref(), Some("text.emphasis"));
        assert_eq!(name_at(2, "[link]", 1).as_deref(), Some("text.reference"));
        assert_eq!(name_at(2, "~~strike~~", 2).as_deref(), Some("text.strike"));
        // The block half is still there.
        assert_eq!(name_at(0, "#", 0).as_deref(), Some("keyword"));
    }

    const DOC: &str = "\
# Head `x`

A para with **bold** and `code` and *it* and [link](http://x) and ~~strike~~.

> quote

- item

```rust
fn main() {}
```

<div>html</div>

---
";

    fn style_in(src: &str, row: usize, text: &str, off: usize) -> Option<Style> {
        let mut buf = Buffer::new();
        buf.set_rows(src.lines().map(|l| l.chars().collect()).collect());
        buf.name = Some(std::path::PathBuf::from("x.md"));
        let mut hl = Highlighter::new();
        hl.refresh(&buf);
        let line = src.split('\n').nth(row).expect("row in range");
        let col = line.find(text).expect("probe text on the row") + off;
        hl.style_at(Pos { row, col })
    }

    #[test]
    fn inline_constructs_are_coloured_and_told_apart() {
        // The block grammar cannot see emphasis, code spans or links.
        let strong = style_in(DOC, 2, "**bold**", 2).expect("strong text is coloured");
        let code = style_in(DOC, 2, "`code`", 1).expect("a code span is coloured");
        let emphasis = style_in(DOC, 2, "*it*", 1).expect("emphasis is coloured");
        let link = style_in(DOC, 2, "[link]", 1).expect("link text is coloured");
        let url = style_in(DOC, 2, "http://x", 0).expect("a URL is coloured");
        let strike = style_in(DOC, 2, "~~strike~~", 2).expect("struck text is coloured");

        // The four kinds are told apart; a link's label and destination share one colour.
        let kinds = [
            ("strong", &strong),
            ("code", &code),
            ("emphasis", &emphasis),
            ("strike", &strike),
        ];
        for (i, (an, a)) in kinds.iter().enumerate() {
            for (bn, b) in &kinds[i + 1..] {
                assert_ne!(a, b, "{an} and {bn} must look different");
            }
        }
        assert_eq!(link, url, "a link and its destination are one construct");
        for (name, style) in [("link", &link), ("url", &url)] {
            assert_ne!(style, &strong, "{name} must not read as emphasis");
            assert_ne!(style, &code, "{name} must not read as code");
        }
        // And no construct wears the delimiter's grey, or prose's default.
        let delimiter = style_in(DOC, 2, "**bold**", 0).expect("delimiters are coloured");
        for (name, style) in [
            ("strong", &strong),
            ("code", &code),
            ("emphasis", &emphasis),
            ("link", &link),
            ("strike", &strike),
        ] {
            assert_ne!(style, &delimiter, "{name} must not wear the delimiter grey");
            assert_ne!(style, &Style::new(), "{name} must not read as plain prose");
        }
        // And each carries the weight nano's markdown mode gives it.
        assert_eq!(strong.top(), Role::Strong, "strong");
        assert!(
            emphasis.attrs.contains(crate::style::Attrs::ITALIC),
            "emphasis"
        );
        assert_eq!(strike.top(), Role::Faint, "strike");
        assert_eq!(code, theme("text.literal"), "code spans read as code");
    }

    #[test]
    fn the_two_passes_overlay_instead_of_clobbering() {
        // A heading's text is yellow, but a code span inside it must still be code.
        let heading = style_in(DOC, 0, "Head", 0).expect("heading text is coloured");
        let inner_code = style_in(DOC, 0, "`x`", 1).expect("code inside a heading");
        assert_ne!(heading, inner_code, "the code span must not be swallowed");
        assert_eq!(inner_code, theme("text.literal"));
        // The marker keeps the block pass's colour.
        assert_eq!(style_in(DOC, 0, "#", 0), Some(theme("keyword")));
    }

    #[test]
    fn block_structure_still_works() {
        // The inline pass must not undo what the block pass established.
        assert_eq!(
            style_in(DOC, 4, "> quote", 0),
            Some(theme("punctuation.bracket")),
            "block quote marker",
        );
        assert_eq!(
            style_in(DOC, 6, "- item", 0),
            Some(theme("punctuation.bracket")),
            "list marker",
        );
        assert_eq!(
            style_in(DOC, 14, "---", 0),
            Some(theme("comment")),
            "thematic break",
        );
        // A fenced body reads as code (nano colours the whole fence).
        assert!(style_in(DOC, 9, "fn main", 0).is_some(), "fence body");
        // Raw HTML is a tag.
        assert_eq!(style_in(DOC, 12, "<div>html</div>", 0), Some(theme("tag")),);
    }

    #[test]
    fn block_continuation_indentation_is_not_painted() {
        // `(block_continuation) @punctuation.bracket` is not in the query: it spans indentation.
        let src = "- **A:** first line\n  continued here\n- **B:** another\n  also continued\n";
        let mut buf = Buffer::new();
        buf.set_rows(src.lines().map(|l| l.chars().collect()).collect());
        buf.name = Some(std::path::PathBuf::from("x.md"));
        let mut hl = Highlighter::new();
        hl.refresh(&buf);
        for row in [1usize, 3] {
            for col in 0..2 {
                assert_eq!(
                    hl.style_at(Pos { row, col }),
                    None,
                    "row {row} col {col}: continuation indentation is not content"
                );
            }
        }
        // …while the bullet markers themselves are still painted.
        assert!(hl.style_at(Pos { row: 0, col: 0 }).is_some());
        assert!(hl.style_at(Pos { row: 2, col: 0 }).is_some());
    }

    #[test]
    fn inline_ranges_cover_the_inline_text_and_skip_parsed_children() {
        let mut parser = Parser::new();
        parser.set_language(&Lang::Markdown.language()).unwrap();
        let tree = parser.parse(DOC.as_bytes(), None).unwrap();
        let ranges = markdown_inline_ranges(&tree);
        assert!(!ranges.is_empty());
        // Sorted and disjoint — tree-sitter's own requirement.
        for w in ranges.windows(2) {
            assert!(w[0].1 <= w[1].0, "unsorted or overlapping: {ranges:?}");
        }
        // The `**bold**` text is inline content, so some range covers it.
        let at = DOC.find("bold").unwrap();
        assert!(
            ranges.iter().any(|(s, e)| *s <= at && at < *e),
            "no inline range covers the emphasis text"
        );
        // A heading's marker is block structure, not inline content.
        let hash = DOC.find('#').unwrap();
        assert!(
            !ranges.iter().any(|(s, e)| *s <= hash && hash < *e),
            "the heading marker must not be handed to the inline grammar"
        );
    }

    #[test]
    fn one_nodes_backtick_never_pairs_with_another_nodes() {
        // One node's backtick must not pair with another node's (one stream per parse).
        let src = "Para one ends with a lone backtick `\n\nanother `code` span here.\n";
        let mut hl = Highlighter::new();
        let grid = hl.classes(src, Lang::Markdown);
        let cap = |off: usize| -> Option<String> {
            grid.iter()
                .flat_map(|r| r.iter())
                .nth(off)
                .cloned()
                .flatten()
        };
        // Offsets of the two inline nodes, from the block tree.
        let mut parser = Parser::new();
        parser.set_language(&Lang::Markdown.language()).unwrap();
        let tree = parser.parse(src.as_bytes(), None).unwrap();
        let groups = markdown_inline_node_ranges(&tree);
        assert_eq!(groups.len(), 2, "two paragraphs, two inline nodes");
        let (second_start, _) = groups[1][0];
        assert_eq!(&src[second_start..second_start + 7], "another");
        // The prose of the second paragraph is NOT a code span.
        for off in second_start..second_start + 7 {
            assert_ne!(
                cap(off).as_deref(),
                Some("text.literal"),
                "offset {off} was swallowed by the previous node's backtick"
            );
        }
        // …and the second paragraph's own code span still works.
        let code = src.find("`code`").unwrap() + 1;
        assert_eq!(cap(code).as_deref(), Some("text.literal"));
    }
}

#[cfg(test)]
mod window_tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn a_window_matches_a_full_highlight_inside_it() {
        let mut src = String::new();
        for i in 0..400 {
            src.push_str(&format!(
                "/// doc {i}\npub fn f{i}(x: usize) -> usize {{ let y = x * {i}; y + 1 }}\n\n"
            ));
        }
        let mut buf = Buffer::new();
        buf.set_rows(src.lines().map(|l| l.chars().collect()).collect());
        buf.name = Some(std::path::PathBuf::from("big.rs"));

        let mut full = Highlighter::new();
        full.refresh(&buf);
        assert_eq!(full.styled_window(), None, "a full refresh styles row 0 up");

        for (first, last) in [(0usize, 20usize), (100, 140), (700, 799)] {
            let mut win = Highlighter::new();
            win.refresh_window(&buf, Window::rows(first, last));
            assert_eq!(
                win.styled_window(),
                Some(Window::rows(first, last)),
                "the window is recorded as asked for"
            );
            let mut styled = 0usize;
            for row in first..=last {
                let line = buf.row(row);
                for col in 0..line.len() {
                    let p = Pos { row, col };
                    assert_eq!(
                        win.style_at(p),
                        full.style_at(p),
                        "row {row} col {col} differs between the window and the full pass"
                    );
                    styled += 1;
                }
            }
            assert!(styled > 100, "the window actually styled something");
            // Outside the window there is no answer, which the renderer reads as uncoloured.
            if first > 0 {
                assert_eq!(
                    win.style_at(Pos {
                        row: first - 1,
                        col: 0
                    }),
                    None
                );
            }
            assert_eq!(
                win.style_at(Pos {
                    row: last + 1,
                    col: 0
                }),
                None
            );
        }
    }

    #[test]
    fn a_window_can_be_part_of_a_single_enormous_row() {
        const EDGE: usize = 32;
        // One row, long enough that a whole-row window would be the document.
        let row: String = (0..40_000)
            .map(|i| format!("function f{i}(a,b){{return a+b}}"))
            .collect();
        let mut buf = Buffer::new();
        buf.set_rows(vec![row.chars().collect()]);
        buf.name = Some(std::path::PathBuf::from("bundle.js"));
        assert_eq!(buf.row_count(), 1, "the document is one row");
        assert!(buf.row(0).len() > 500_000, "and a big one");

        let mut full = Highlighter::new();
        full.refresh(&buf);

        // A window over 2,000 characters of it, 100,000 in.
        let win = Window::cols(0, 100_000, 102_000);
        assert!(win.char_count(buf.row_count(), |r| buf.row(r).len()) < 2_100);
        let mut hl = Highlighter::new();
        hl.refresh_window(&buf, win);
        assert_eq!(hl.styled_window(), Some(win));
        // Inside the window, away from its edges, the colours are a full pass's.
        let interior = 100_000 + EDGE..102_000 - EDGE;
        for col in interior.clone() {
            let p = Pos { row: 0, col };
            assert_eq!(
                hl.style_at(p),
                full.style_at(p),
                "col {col} differs between the window and the full pass"
            );
        }
        assert!(interior.count() > 1_900, "most of the window is interior");
        // At the very edges a construct from outside is coloured as if it opened inside.
        let edge_differs = (100_000..100_000 + EDGE)
            .chain(102_000 - EDGE..102_000)
            .filter(|c| {
                hl.style_at(Pos { row: 0, col: *c }) != full.style_at(Pos { row: 0, col: *c })
            })
            .count();
        println!(
            "{edge_differs} of {} edge columns differ (the documented trade)",
            EDGE * 2
        );
        // Outside the window there is no answer; the row is left uncoloured rather than wrongly coloured.
        assert_eq!(hl.style_at(Pos { row: 0, col: 0 }), None);
        assert_eq!(
            hl.style_at(Pos {
                row: 0,
                col: 102_001
            }),
            None
        );
    }

    #[test]
    fn a_window_costs_the_window_not_the_document() {
        let build = |lines: usize| {
            let mut src = String::new();
            for i in 0..lines {
                src.push_str(&format!("pub fn f{i}(x: usize) -> usize {{ x + {i} }}\n"));
            }
            let mut buf = Buffer::new();
            buf.set_rows(src.lines().map(|l| l.chars().collect()).collect());
            buf.name = Some(std::path::PathBuf::from("big.rs"));
            buf
        };
        let small = build(2_000);
        let large = build(40_000);
        let time_window = |buf: &Buffer| {
            let mut hl = Highlighter::new();
            // Warm, then measure.
            hl.refresh_window(buf, Window::rows(1_000, 1_060));
            let t = Instant::now();
            for _ in 0..5 {
                hl.refresh_window(buf, Window::rows(1_000, 1_060));
            }
            t.elapsed().div_f64(5.0).as_secs_f64() / buf.row_count() as f64
        };
        let a = time_window(&small);
        let b = time_window(&large);
        println!(
            "window cost per buffer row: {:.3} µs at 2k lines, {:.3} µs at 40k",
            a * 1e6,
            b * 1e6
        );
        // Per row, the 20× larger buffer must not cost meaningfully more.
        assert!(
            b < a * 4.0 + 1e-9,
            "per-row window cost grew with the document: {a:.3e} → {b:.3e} s/row"
        );
    }
}

#[cfg(test)]
mod content_detection {
    use super::*;

    fn sniff(sample: &str) -> Option<Lang> {
        detect_sample(None, sample)
    }

    #[test]
    fn an_etc_default_shell_fragment_is_bash() {
        let grub = "# If you change this file, run 'update-grub' afterwards to update\n\
                    # /boot/grub/grub.cfg.\n\
                    GRUB_DEFAULT=0\n\
                    GRUB_TIMEOUT=5\n\
                    GRUB_CMDLINE_LINUX_DEFAULT=\"quiet splash\"\n";
        assert_eq!(sniff(grub), Some(Lang::Bash));
        // `os-release` and `environment`: quoted values, no spaces around the `=`.
        assert_eq!(
            sniff("PRETTY_NAME=\"Ubuntu 26.04.1 LTS\"\nNAME=\"Ubuntu\"\n"),
            Some(Lang::Bash)
        );
        assert_eq!(
            sniff("PATH=\"/usr/local/sbin:/usr/bin\"\n"),
            Some(Lang::Bash)
        );
    }

    #[test]
    fn ini_by_shape_and_not_by_name() {
        assert_eq!(
            sniff("[Unit]\nDescription=thing\nWants=network.target\n"),
            Some(Lang::Ini),
            "a systemd unit"
        );
        assert_eq!(
            sniff("# Arch Linux mirrorlist\nServer = https://mirror.example/arch\n"),
            Some(Lang::Ini),
            "a mirrorlist: `key = value` with no section"
        );
    }

    #[test]
    fn a_diff_header_pair_is_a_diff() {
        assert_eq!(
            sniff("--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1 +1 @@\n"),
            Some(Lang::Diff)
        );
        // `--- ` alone is a horizontal rule or a signature, not a diff.
        assert_eq!(sniff("--- just a line of dashes\n"), None);
    }

    #[test]
    fn columnar_config_gets_no_language() {
        for (what, sample) in [
            (
                "fstab",
                "UUID=41A6-A18F   /boot/efi   vfat   umask=0077   0   1\n",
            ),
            (
                "hosts",
                "127.0.0.1\tlocalhost\n::1\t\tlocalhost ip6-localhost\n",
            ),
            ("passwd", "root:x:0:0:root:/root:/bin/bash\n"),
            ("login.defs", "MAIL_DIR\t/var/mail\n"),
            ("inputrc", "set input-meta on\n"),
            ("services", "http\t\t80/tcp\t\twww\n"),
        ] {
            assert_eq!(sniff(sample), None, "{what} should get no language");
        }
    }

    #[test]
    fn a_name_beats_the_contents() {
        assert_eq!(
            detect_sample(Some(Path::new("thing.py")), "FOO=1\n"),
            Some(Lang::Python)
        );
        assert_eq!(
            detect_sample(Some(Path::new("thing.sh")), "[section]\nkey = value\n"),
            Some(Lang::Bash)
        );
        // And the extension list that came from linguist's own `INI` entry.
        for name in ["a.service", "a.socket", "a.timer", "a.desktop", "a.mount"] {
            assert_eq!(
                detect_sample(Some(Path::new(name)), ""),
                Some(Lang::Ini),
                "{name}"
            );
        }
    }

    #[test]
    fn a_shebang_is_line_one_and_nothing_else() {
        assert_eq!(sniff("#!/usr/bin/env python3\nx=1\n"), Some(Lang::Python));
        // On line two it is a comment, and the shape rules do not read comments.
        assert_eq!(sniff("\n#!/usr/bin/env python3\n"), None);
    }

    #[test]
    fn the_misfires_are_known() {
        assert_eq!(sniff("x=1\nprint(x)\n"), Some(Lang::Bash));
    }

    #[test]
    fn the_sample_is_bounded() {
        let mut b = Buffer::new();
        b.set_rows(vec![vec!['x'; 100_000]; 40]);
        let s = sample_of(&b);
        assert!(s.len() <= SAMPLE_BYTES + 1, "sample is {} bytes", s.len());
        assert!(s.lines().count() <= SAMPLE_LINES);
    }
}

#[cfg(test)]
mod linguist_table {
    use super::*;
    use std::path::Path;

    const FIXTURE: &str = include_str!("../tests/fixtures/linguist/our-languages.tsv");

    fn detects(kind: &str, value: &str) -> Option<Lang> {
        match kind {
            "ext" => detect_sample(Some(Path::new(&format!("x.{value}"))), ""),
            "filename" => detect_sample(Some(Path::new(value)), ""),
            "interpreter" => detect_sample(None, &format!("#!/usr/bin/env {value}\n")),
            other => panic!("the fixture has a kind {other:?} this test cannot ask about"),
        }
    }

    const OVERRIDES: &[(&str, &str, Lang)] = &[];

    #[test]
    fn every_row_of_linguists_data_detects_as_its_language() {
        let mut n = 0usize;
        let mut wrong: Vec<String> = Vec::new();
        for line in FIXTURE.lines() {
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            let mut it = line.split('\t');
            let (name, kind, value) = match (it.next(), it.next(), it.next()) {
                (Some(a), Some(b), Some(c)) => (a, b, c),
                _ => panic!("bad fixture row {line:?}"),
            };
            let want = Lang::from_name(name)
                .unwrap_or_else(|| panic!("the fixture names {name:?}, which no mode answers to"));
            let over = OVERRIDES
                .iter()
                .find(|(k, v, _)| *k == kind && *v == value)
                .map(|(_, _, l)| *l);
            let expected = over.unwrap_or(want);
            let got = detects(kind, value);
            if got != Some(expected) {
                wrong.push(format!(
                    "{kind} {value:?} should be {} ({name}){}{:?}",
                    expected.name(),
                    if over.is_some() {
                        ", overridden: "
                    } else {
                        ", got "
                    },
                    got
                ));
            }
            n += 1;
        }
        assert!(n > 400, "the fixture went missing: {n} rows read");
        assert!(
            wrong.is_empty(),
            "{} of {n} rows disagree:\n  {}",
            wrong.len(),
            wrong.join("\n  ")
        );
    }

    #[test]
    fn the_table_holds_the_rows_the_fixture_does() {
        let fixture = FIXTURE
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .count();
        let table =
            linguist::EXTENSIONS.len() + linguist::FILENAMES.len() + linguist::INTERPRETERS.len();
        assert_eq!(table, fixture, "the table and the fixture disagree in size");
        assert!(
            linguist::EXTENSIONS.len() > 200,
            "{} extensions",
            linguist::EXTENSIONS.len()
        );
        assert!(
            linguist::FILENAMES.len() > 140,
            "{} names",
            linguist::FILENAMES.len()
        );
        assert!(
            linguist::INTERPRETERS.len() > 50,
            "{} interpreters",
            linguist::INTERPRETERS.len()
        );
    }
}
