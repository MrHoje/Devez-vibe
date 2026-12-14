use std::{cell::RefCell, collections::HashMap};

use tree_sitter::{Language, Parser};
use tree_sitter_highlight::{HighlightConfiguration, HighlightEvent, Highlighter};

const HIGHLIGHT_NAMES: &[&str] = &[
    "attribute",
    "comment",
    "constant",
    "constant.builtin",
    "constructor",
    "function",
    "function.method",
    "keyword",
    "keyword.operator",
    "module",
    "number",
    "property",
    "property.definition",
    "string",
    "string.escape",
    "tag",
    "type",
    "type.builtin",
    "variable",
    "variable.builtin",
    "variable.parameter",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyntaxKind {
    Plain,
    Comment,
    String,
    Keyword,
    Number,
    Type,
    Function,
    Attribute,
    Property,
}

#[derive(Clone)]
pub struct SyntaxSpan {
    pub text: String,
    pub kind: SyntaxKind,
}

/// One grammar ready to highlight: its parser, compiled queries and the
/// highlighter that walks them.
struct Grammar {
    parser: Parser,
    config: HighlightConfiguration,
    highlighter: Highlighter,
}

/// One grammar's highlighted lines, `None` for a line that does not parse.
type LineCache = HashMap<String, Option<Vec<SyntaxSpan>>>;

thread_local! {
    /// Compiling a grammar's highlight queries takes 10–60ms, while parsing a line
    /// takes microseconds, and the renderer highlights code one line at a time.
    /// Building each grammar once per thread keeps a code block from costing a
    /// query compile per line on every frame. `None` remembers a grammar that
    /// failed to build, so it is not retried on every line.
    static GRAMMARS: RefCell<HashMap<&'static str, Option<Grammar>>> = RefCell::new(HashMap::new());
    /// Highlighted lines by grammar. A rewrap or a streaming frame renders the
    /// same code lines again, and each one costs a parse and a query walk.
    static LINES: RefCell<HashMap<&'static str, LineCache>> = RefCell::new(HashMap::new());
}

/// shortcut: the line cache is dropped whole once it holds this many lines;
/// switch to LRU eviction if long sessions show rewraps missing the cache.
const LINE_CACHE_ENTRIES: usize = 4096;
/// Only line-sized sources are kept. Ordinary code lines keep the cache under a
/// megabyte; 4,096 lines at this limit with their spans can reach a few.
const LINE_CACHE_MAX_BYTES: usize = 512;

impl Grammar {
    fn new(
        language: Language,
        name: &'static str,
        highlights: &str,
        injections: &str,
        locals: &str,
    ) -> Option<Self> {
        let mut parser = Parser::new();
        parser.set_language(&language).ok()?;
        let highlights = if name == "c_sharp" {
            format!("{highlights}\n(property_declaration name: (identifier) @property)")
        } else {
            highlights.to_owned()
        };
        let mut config =
            HighlightConfiguration::new(language, name, &highlights, injections, locals).ok()?;
        config.configure(HIGHLIGHT_NAMES);
        Some(Self {
            parser,
            config,
            highlighter: Highlighter::new(),
        })
    }

    fn highlight(&mut self, source: &str) -> Option<Vec<SyntaxSpan>> {
        if self.parser.parse(source, None)?.root_node().has_error() {
            return None;
        }
        let events = self
            .highlighter
            .highlight(&self.config, source.as_bytes(), None, |_| None)
            .ok()?;
        let mut current = Vec::new();
        let mut result = Vec::new();

        for event in events {
            match event.ok()? {
                HighlightEvent::HighlightStart(highlight) => current.push(highlight.0),
                HighlightEvent::HighlightEnd => {
                    current.pop();
                }
                HighlightEvent::Source { start, end } => push_span(
                    &mut result,
                    &source[start..end],
                    current
                        .last()
                        .and_then(|index| HIGHLIGHT_NAMES.get(*index))
                        .map_or(SyntaxKind::Plain, |name| syntax_kind(name)),
                ),
            }
        }

        Some(result)
    }
}

/// Highlights languages whose grammar ships with a Tree-sitter query. Unknown
/// languages deliberately return `None` so the renderer retains its compact
/// fallback highlighter instead of dropping all colour.
pub fn highlight(source: &str, language: &str) -> Option<Vec<SyntaxSpan>> {
    let (language, name, highlights, injections, locals) = configuration_parts(language)?;
    let cacheable = source.len() <= LINE_CACHE_MAX_BYTES;
    if cacheable
        && let Some(hit) = LINES.with(|lines| {
            lines
                .borrow()
                .get(name)
                .and_then(|grammar| grammar.get(source))
                .cloned()
        })
    {
        return hit;
    }
    let spans = GRAMMARS.with(|grammars| {
        grammars
            .borrow_mut()
            .entry(name)
            .or_insert_with(|| Grammar::new(language, name, highlights, injections, locals))
            .as_mut()?
            .highlight(source)
    });
    if cacheable {
        LINES.with(|lines| {
            let mut lines = lines.borrow_mut();
            if lines.values().map(HashMap::len).sum::<usize>() >= LINE_CACHE_ENTRIES {
                lines.clear();
            }
            lines
                .entry(name)
                .or_default()
                .insert(source.to_owned(), spans.clone());
        });
    }
    spans
}

fn configuration_parts(
    language: &str,
) -> Option<(
    Language,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
)> {
    match language {
        "rs" | "rust" => Some((
            tree_sitter_rust::LANGUAGE.into(),
            "rust",
            tree_sitter_rust::HIGHLIGHTS_QUERY,
            tree_sitter_rust::INJECTIONS_QUERY,
            "",
        )),
        "cs" | "csharp" | "c#" => Some((
            tree_sitter_c_sharp::LANGUAGE.into(),
            "c_sharp",
            tree_sitter_c_sharp::HIGHLIGHTS_QUERY,
            "",
            "",
        )),
        "ts" | "typescript" => Some((
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            "typescript",
            tree_sitter_typescript::HIGHLIGHTS_QUERY,
            "",
            tree_sitter_typescript::LOCALS_QUERY,
        )),
        "tsx" => Some((
            tree_sitter_typescript::LANGUAGE_TSX.into(),
            "tsx",
            tree_sitter_typescript::HIGHLIGHTS_QUERY,
            "",
            tree_sitter_typescript::LOCALS_QUERY,
        )),
        "js" | "jsx" | "javascript" | "mjs" | "cjs" => Some((
            tree_sitter_javascript::LANGUAGE.into(),
            "javascript",
            tree_sitter_javascript::HIGHLIGHT_QUERY,
            tree_sitter_javascript::INJECTIONS_QUERY,
            tree_sitter_javascript::LOCALS_QUERY,
        )),
        "py" | "python" => Some((
            tree_sitter_python::LANGUAGE.into(),
            "python",
            tree_sitter_python::HIGHLIGHTS_QUERY,
            "",
            "",
        )),
        "json" | "jsonc" => Some((
            tree_sitter_json::LANGUAGE.into(),
            "json",
            tree_sitter_json::HIGHLIGHTS_QUERY,
            "",
            "",
        )),
        "sh" | "bash" | "zsh" | "shell" => Some((
            tree_sitter_bash::LANGUAGE.into(),
            "bash",
            tree_sitter_bash::HIGHLIGHT_QUERY,
            "",
            "",
        )),
        _ => None,
    }
}

fn syntax_kind(name: &str) -> SyntaxKind {
    match name {
        "comment" => SyntaxKind::Comment,
        "string" | "string.escape" => SyntaxKind::String,
        "constant" | "constant.builtin" | "number" => SyntaxKind::Number,
        "keyword" | "keyword.operator" | "tag" => SyntaxKind::Keyword,
        "type" | "type.builtin" | "module" => SyntaxKind::Type,
        "constructor" | "function" | "function.method" => SyntaxKind::Function,
        "attribute" => SyntaxKind::Attribute,
        "property" | "property.definition" => SyntaxKind::Property,
        _ => SyntaxKind::Plain,
    }
}

fn push_span(spans: &mut Vec<SyntaxSpan>, text: &str, kind: SyntaxKind) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = spans.last_mut()
        && last.kind == kind
    {
        last.text.push_str(text);
        return;
    }
    spans.push(SyntaxSpan {
        text: text.to_owned(),
        kind,
    });
}

#[cfg(test)]
mod tests {
    use super::{Grammar, SyntaxKind, SyntaxSpan, configuration_parts, highlight};

    /// The line cache is dropped whole when full and never keeps a source past
    /// the size limit, so it stays bounded while answers keep matching.
    #[test]
    fn the_line_cache_stays_bounded_and_correct() {
        let cached_lines = || {
            super::LINES.with(|lines| lines.borrow().values().map(|grammar| grammar.len()).sum::<usize>())
        };
        for index in 0..super::LINE_CACHE_ENTRIES + 10 {
            assert!(highlight(&format!("let value_{index} = {index};"), "rust").is_some());
            assert!(cached_lines() <= super::LINE_CACHE_ENTRIES);
        }
        let long = format!("let text = \"{}\";", "x".repeat(super::LINE_CACHE_MAX_BYTES));
        let before = cached_lines();
        assert!(highlight(&long, "rust").is_some());
        assert_eq!(cached_lines(), before);
        let spans = highlight("let value_7 = 7;", "rust").expect("Rust grammar");
        assert!(spans.iter().any(|span| span.text == "let" && span.kind == SyntaxKind::Keyword));
    }

    /// The cached grammar keeps one parser and highlighter across calls, so a
    /// line that fails to parse must not change how the next one is coloured.
    #[test]
    fn a_reused_grammar_highlights_like_a_fresh_one() {
        let samples = [
            ("rust", "fn main() { let x = \"a\"; }"),
            ("rust", "let broken = ("),
            ("rust", "    // 주석"),
            ("python", "def f(x):\n    return x + 1"),
            ("csharp", "public class A { int B { get; set; } }"),
            ("bash", "echo \"$HOME\" | grep x"),
            ("json", "{\"a\": [1, true]}"),
            ("typescript", "const a: number = 1;"),
            ("tsx", "const a = <div>hi</div>;"),
            ("javascript", "app.title();"),
        ];
        let flat = |spans: Option<Vec<SyntaxSpan>>| {
            spans.map(|spans| {
                spans
                    .into_iter()
                    .map(|span| (span.text, span.kind))
                    .collect::<Vec<_>>()
            })
        };
        for _ in 0..2 {
            for (language, source) in samples {
                let (grammar, name, highlights, injections, locals) =
                    configuration_parts(language).expect("known language");
                let fresh = Grammar::new(grammar, name, highlights, injections, locals)
                    .expect("grammar builds")
                    .highlight(source);
                assert_eq!(flat(highlight(source, language)), flat(fresh), "{language}: {source}");
            }
        }
    }

    #[test]
    fn csharp_keeps_attributes_properties_and_types_distinct() {
        let spans = highlight(
            "[Obsolete] public sealed class Job { string Name { get; set; } }",
            "csharp",
        )
        .expect("C# grammar");
        assert!(
            spans
                .iter()
                .any(|span| span.text == "Obsolete" && span.kind == SyntaxKind::Attribute)
        );
        assert!(
            spans
                .iter()
                .any(|span| span.text == "Job" && span.kind == SyntaxKind::Type)
        );
        assert!(
            spans
                .iter()
                .any(|span| span.text == "Name" && span.kind == SyntaxKind::Property)
        );
    }

    #[test]
    fn javascript_does_not_treat_property_as_a_type() {
        let spans = highlight(
            "const app = { title: \"Devez\" }; app.title();",
            "javascript",
        )
        .expect("JavaScript grammar");
        assert!(
            spans
                .iter()
                .any(|span| span.text == "const" && span.kind == SyntaxKind::Keyword)
        );
        assert!(
            spans
                .iter()
                .any(|span| span.text == "\"Devez\"" && span.kind == SyntaxKind::String)
        );
        assert!(
            spans
                .iter()
                .any(|span| span.text == "title" && span.kind == SyntaxKind::Property)
        );
    }
}
