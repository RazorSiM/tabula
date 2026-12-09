//! Authored syntax colors for fenced code blocks (the canvas's `--color-syn-*`
//! roles) powered by `syntect` + `two-face`'s bundled 150+ language grammars.

use std::ops::Range;
use std::str::FromStr;
use std::sync::OnceLock;

use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};

/// The canvas's syntax roles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Plain code text (`--color-text` at the render layer).
    Plain,
    Key,
    Str,
    Num,
    Fn,
    Com,
    Punct,
}

static SYNTAX_SET: OnceLock<SyntaxSet> = OnceLock::new();

fn syntax_set() -> &'static SyntaxSet {
    SYNTAX_SET.get_or_init(two_face::syntax::extra_no_newlines)
}

/// Resolves a fence info string (e.g. `rust`, `ts`, `python`, `nix`) to a
/// `syntect` grammar, normalizing common Markdown fence aliases.
pub fn find_syntax(lang: &str) -> Option<&'static SyntaxReference> {
    let token = lang
        .trim()
        .split(|c: char| c.is_whitespace() || c == ',')
        .next()
        .unwrap_or("")
        .trim();
    if token.is_empty() {
        return None;
    }

    let ss = syntax_set();
    let lower = token.to_ascii_lowercase();
    let alias = match lower.as_str() {
        "rs" => Some("Rust"),
        "ts" => Some("TypeScript"),
        "tsx" => Some("TSX"),
        "js" | "mjs" | "cjs" => Some("JavaScript"),
        "jsx" => Some("JSX"),
        "py" | "python3" => Some("Python"),
        "sh" | "bash" | "zsh" | "shell" => Some("Bourne Again Shell (bash)"),
        "yml" => Some("YAML"),
        "md" | "markdown" => Some("Markdown"),
        "rb" => Some("Ruby"),
        "cpp" | "cc" | "cxx" => Some("C++"),
        "cs" | "csharp" => Some("C#"),
        "kt" => Some("Kotlin"),
        "nix" => Some("Nix"),
        "toml" => Some("TOML"),
        "json" | "jsonc" => Some("JSON"),
        "sql" => Some("SQL"),
        "go" | "golang" => Some("Go"),
        "html" | "htm" => Some("HTML"),
        "css" => Some("CSS"),
        "scss" => Some("SCSS"),
        "zig" => Some("Zig"),
        "dockerfile" | "docker" => Some("Dockerfile"),
        "diff" | "patch" => Some("Diff"),
        "typst" | "typ" => Some("Typst"),
        "vue" => Some("Vue"),
        "svelte" => Some("Svelte"),
        "haskell" | "hs" => Some("Haskell"),
        "ocaml" | "ml" => Some("OCaml"),
        "elixir" | "ex" => Some("Elixir"),
        "lua" => Some("Lua"),
        "java" => Some("Java"),
        "swift" => Some("Swift"),
        "php" => Some("PHP"),
        "c" => Some("C"),
        "xml" => Some("XML"),
        "graphql" | "gql" => Some("GraphQL"),
        "proto" | "protobuf" => Some("Protocol Buffer"),
        "tf" | "hcl" => Some("Terraform"),
        _ => None,
    };

    if let Some(name) = alias
        && let Some(syn) = ss.find_syntax_by_name(name)
    {
        return Some(syn);
    }

    ss.find_syntax_by_token(token).or_else(|| {
        ss.syntaxes()
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(token))
    })
}

/// Highlights an entire fenced code block sequentially so multi-line strings and
/// block comments maintain state across lines. Every non-empty line's returned
/// spans partition `0..line.len()` in order; empty lines return `Vec::new()`.
pub fn highlight_block(lang: &str, lines: &[&str]) -> Vec<Vec<(Range<usize>, Role)>> {
    let Some(syntax) = find_syntax(lang) else {
        return lines
            .iter()
            .map(|l| {
                if l.is_empty() {
                    Vec::new()
                } else {
                    vec![(0..l.len(), Role::Plain)]
                }
            })
            .collect();
    };

    let ss = syntax_set();
    let mut state = ParseState::new(syntax);
    let mut stack = ScopeStack::new();
    let mut out = Vec::with_capacity(lines.len());

    for &line in lines {
        if line.is_empty() {
            let _ = state.parse_line("", ss);
            out.push(Vec::new());
            continue;
        }
        let Ok(ops) = state.parse_line(line, ss) else {
            out.push(vec![(0..line.len(), Role::Plain)]);
            continue;
        };

        let mut spans: Vec<(Range<usize>, Role)> = Vec::new();
        let mut cursor = 0usize;
        for (offset, op) in ops {
            let clamped = offset.min(line.len());
            if clamped > cursor {
                let role = role_for_stack(&stack);
                push_span(&mut spans, cursor..clamped, role);
                cursor = clamped;
            }
            let _ = stack.apply(&op);
        }
        if cursor < line.len() {
            let role = role_for_stack(&stack);
            push_span(&mut spans, cursor..line.len(), role);
        }
        if spans.is_empty() {
            spans.push((0..line.len(), Role::Plain));
        }
        out.push(spans);
    }
    out
}

fn push_span(spans: &mut Vec<(Range<usize>, Role)>, range: Range<usize>, role: Role) {
    if range.start >= range.end {
        return;
    }
    if let Some((prev_range, prev_role)) = spans.last_mut()
        && *prev_role == role
        && prev_range.end == range.start
    {
        prev_range.end = range.end;
        return;
    }
    spans.push((range, role));
}

struct ScopeMatchers {
    comment: Scope,
    string: Scope,
    meta_interpolation: Scope,
    punct_interpolation: Scope,
    num: [Scope; 3],
    func: [Scope; 5],
    punct: [Scope; 2],
    key: [Scope; 9],
}

impl ScopeMatchers {
    fn new() -> Self {
        let s = |name: &str| Scope::from_str(name).expect("valid static TextMate scope");
        Self {
            comment: s("comment"),
            string: s("string"),
            meta_interpolation: s("meta.interpolation"),
            punct_interpolation: s("punctuation.section.interpolation"),
            num: [
                s("constant.numeric"),
                s("constant.language"),
                s("constant.character"),
            ],
            func: [
                s("entity.name.function"),
                s("support.function"),
                s("variable.function"),
                s("support.macro"),
                s("entity.name.macro"),
            ],
            punct: [s("keyword.operator"), s("punctuation")],
            key: [
                s("keyword"),
                s("storage"),
                s("entity.name.type"),
                s("entity.name.struct"),
                s("entity.name.class"),
                s("entity.name.tag"),
                s("support.type"),
                s("variable.language"),
                s("entity.other.attribute-name"),
            ],
        }
    }
}

static SCOPE_MATCHERS: OnceLock<ScopeMatchers> = OnceLock::new();

fn scope_matchers() -> &'static ScopeMatchers {
    SCOPE_MATCHERS.get_or_init(ScopeMatchers::new)
}

fn role_for_stack(stack: &ScopeStack) -> Role {
    let m = scope_matchers();
    let slice = stack.as_slice();
    // Comments and strings keep their role even on inner punctuation scopes
    // (like `/*`, `*/`, `//`, or quotes).
    if slice.iter().any(|&scope| m.comment.is_prefix_of(scope)) {
        return Role::Com;
    }
    let mut in_string = false;
    for &scope in slice {
        if m.string.is_prefix_of(scope) {
            in_string = true;
        } else if m.meta_interpolation.is_prefix_of(scope)
            || m.punct_interpolation.is_prefix_of(scope)
        {
            in_string = false;
        }
    }
    if in_string {
        return Role::Str;
    }
    for &scope in slice.iter().rev() {
        if let Some(role) = role_for_scope(scope, m) {
            return role;
        }
    }
    Role::Plain
}

fn role_for_scope(scope: Scope, m: &ScopeMatchers) -> Option<Role> {
    if m.comment.is_prefix_of(scope) {
        return Some(Role::Com);
    }
    if m.string.is_prefix_of(scope) {
        return Some(Role::Str);
    }
    if m.num.iter().any(|p| p.is_prefix_of(scope)) {
        return Some(Role::Num);
    }
    if m.func.iter().any(|p| p.is_prefix_of(scope)) {
        return Some(Role::Fn);
    }
    if m.punct.iter().any(|p| p.is_prefix_of(scope)) {
        return Some(Role::Punct);
    }
    if m.key.iter().any(|p| p.is_prefix_of(scope)) {
        return Some(Role::Key);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn highlight_rust(line: &str) -> Vec<(Range<usize>, Role)> {
        highlight_block("rust", &[line])
            .into_iter()
            .next()
            .unwrap_or_default()
    }

    fn assert_covers(line: &str, spans: &[(Range<usize>, Role)]) {
        let mut cursor = 0usize;
        for (range, _) in spans {
            assert_eq!(range.start, cursor, "gap in {line:?}: {spans:?}");
            cursor = range.end;
        }
        assert_eq!(
            cursor,
            line.len(),
            "incomplete coverage for {line:?}: {spans:?}"
        );
    }

    #[test]
    fn highlights_the_fences_own_lines() {
        let spans = highlight_rust("fn main() {");
        assert_covers("fn main() {", &spans);
        assert_eq!(spans[0], (0..2, Role::Key), "fn is a keyword");
        assert_eq!(spans[1], (2..3, Role::Plain), "the space stays plain");
        assert_eq!(spans[2], (3..7, Role::Fn), "main is a function");

        let spans = highlight_rust("    println!(\"harbor\");");
        assert_covers("    println!(\"harbor\");", &spans);
        let roles: Vec<Role> = spans.iter().map(|(_, r)| *r).collect();
        assert!(
            roles.contains(&Role::Fn) || roles.contains(&Role::Key),
            "println! is highlighted"
        );
        assert!(
            roles.contains(&Role::Str),
            "the string literal is highlighted"
        );
        assert!(roles.contains(&Role::Punct));
    }

    #[test]
    fn comment_covers_the_rest_of_the_line() {
        let out = highlight_block("rust", &["fn f() {", "} // end of it"]);
        let spans = &out[1];
        assert_covers("} // end of it", spans);
        assert_eq!(spans[0], (0..1, Role::Punct));
        assert_eq!(spans[1], (1..2, Role::Plain));
        assert_eq!(spans[2], (2..14, Role::Com));
    }

    #[test]
    fn spans_cover_every_byte_in_order() {
        for line in ["fn main() {", "    println!(\"harbor\");", "} // end", ""] {
            let spans = highlight_rust(line);
            assert_covers(line, &spans);
        }
    }

    #[test]
    fn highlights_multiple_languages_and_multiline_comments() {
        for (lang, lines) in [
            (
                "typescript",
                vec!["const port: number = 443;", "/* multi", "   line */"],
            ),
            (
                "python",
                vec!["def greet(name):", "    return f'hi {name}' # ok"],
            ),
            ("nix", vec!["{ pkgs ? import <nixpkgs> {} }: pkgs.hello"]),
            ("json", vec!["{\"count\": 42, \"ok\": true}"]),
            ("bash", vec!["echo \"hello\" # world"]),
            ("sql", vec!["SELECT id, title FROM notes WHERE id = 1;"]),
        ] {
            let out = highlight_block(lang, &lines);
            assert_eq!(out.len(), lines.len(), "{lang} line count");
            let mut saw_non_plain = false;
            for (line, spans) in lines.iter().zip(out.iter()) {
                assert_covers(line, spans);
                if spans.iter().any(|(_, r)| *r != Role::Plain) {
                    saw_non_plain = true;
                }
            }
            assert!(saw_non_plain, "{lang} produced non-plain highlight roles");
        }

        let block_com = highlight_block("rust", &["/* start", "still comment */ let x = 1;"]);
        assert_eq!(block_com[0][0].1, Role::Com);
        assert_eq!(block_com[1][0].1, Role::Com);
        assert!(block_com[1].iter().any(|(_, r)| *r == Role::Num));
    }

    #[test]
    fn unknown_language_falls_back_to_plain_cleanly() {
        let out = highlight_block("unknown_lang_xyz", &["hello world", ""]);
        assert_eq!(out[0], vec![(0..11, Role::Plain)]);
        assert!(out[1].is_empty());
    }
}
