//! The prompt templates in `prompts.md`, filled in by their callers.
//!
//! Prose lives in the markdown file so a prompt can be read and edited as text,
//! not as a `format!` string in Rust. This module only parses that file and
//! substitutes values; it holds no prompt of its own.
//!
//! The rules are the ones `prompts.md` documents: a `## name` heading starts a
//! prompt and the first fenced block under it is its template; `{{placeholder}}`
//! is filled by the caller; a line that is only a placeholder disappears when
//! its value is empty, which is how optional lines are written.

use std::{collections::BTreeMap, sync::LazyLock};

/// Every template, keyed by its `##` heading.
static TEMPLATES: LazyLock<BTreeMap<&'static str, &'static str>> =
    LazyLock::new(|| parse(include_str!("../prompts.md")));

/// Fill in `name` with `vars` and return the prompt.
///
/// Panics when `prompts.md` has no such prompt, or when the template names a
/// placeholder that `vars` does not carry: both are programming errors that a
/// test should catch before a run, and a wrong prompt should never reach a model.
pub(crate) fn render(name: &str, vars: &[(&str, &str)]) -> String {
    let Some(template) = TEMPLATES.get(name) else {
        panic!(
            "no prompt named `{name}` in prompts.md; it has: {:?}",
            TEMPLATES.keys().collect::<Vec<_>>()
        );
    };
    render_template(template, vars, name)
}

/// Read the `## name` sections of `markdown` and the first fenced block under
/// each. Headings inside a fence belong to the prompt, not to this file.
fn parse(markdown: &'static str) -> BTreeMap<&'static str, &'static str> {
    let mut templates = BTreeMap::new();
    let mut current: Option<&'static str> = None;
    let mut pos = 0;

    while pos < markdown.len() {
        let end = line_end_at(markdown, pos);
        let line = &markdown[pos..end];

        if let Some(name) = line.strip_prefix("## ") {
            current = Some(name.trim());
        } else if let Some(name) = current
            && line.trim_start().starts_with("```")
        {
            let (body, close) = fenced_block(markdown, end);
            templates.insert(name, body);
            current = None;
            pos = close;
            continue;
        }

        pos = end + 1;
    }

    templates
}

/// The body of the fenced block opening on the line ending at `open`, and the
/// offset of its closing fence.
fn fenced_block(markdown: &'static str, open: usize) -> (&'static str, usize) {
    let body_start = (open + 1).min(markdown.len());
    let mut close = body_start;
    while close < markdown.len() {
        let end = line_end_at(markdown, close);
        if markdown[close..end].trim_start().starts_with("```") {
            break;
        }
        close = (end + 1).min(markdown.len());
    }
    (markdown[body_start..close].trim_matches('\n'), close)
}

fn line_end_at(text: &str, from: usize) -> usize {
    text[from..]
        .find('\n')
        .map(|offset| from + offset)
        .unwrap_or(text.len())
}

/// Substitute `vars` into `template`. A line holding nothing but a placeholder
/// is dropped when that value is empty, so optional lines leave no gap.
fn render_template(template: &str, vars: &[(&str, &str)], name: &str) -> String {
    let mut out = Vec::new();
    for line in template.lines() {
        if let Some(key) = standalone_placeholder(line.trim()) {
            let value = lookup(vars, key, name);
            if !value.is_empty() {
                out.push(value.to_owned());
            }
            continue;
        }
        out.push(substitute(line, vars, name));
    }
    out.join("\n")
}

/// The key of a line that is exactly one placeholder, if it is.
fn standalone_placeholder(line: &str) -> Option<&str> {
    let key = line.strip_prefix("{{")?.strip_suffix("}}")?;
    if key.contains("{{") || key.contains("}}") {
        return None;
    }
    Some(key.trim())
}

fn substitute(line: &str, vars: &[(&str, &str)], name: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;

    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let after = &rest[open + 2..];
        let Some(close) = after.find("}}") else {
            panic!("prompt `{name}` has an unclosed placeholder: {line}");
        };
        out.push_str(lookup(vars, after[..close].trim(), name));
        rest = &after[close + 2..];
    }
    out.push_str(rest);
    out
}

fn lookup<'a>(vars: &[(&str, &'a str)], key: &str, name: &str) -> &'a str {
    match vars.iter().find(|(candidate, _)| *candidate == key) {
        Some((_, value)) => value,
        None => panic!("prompt `{name}` uses `{{{{{key}}}}}`, which the caller does not supply"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The prompts the pipeline renders. A rename in `prompts.md`, or a new
    /// prompt added without a section, fails here rather than at run time.
    const USED: [&str; 6] = [
        "member-contribution",
        "topic-appearance",
        "bill-appearance",
        "bill-journey",
        "sitting",
        "news-relevance",
    ];

    #[test]
    fn every_prompt_the_pipeline_uses_has_a_template() {
        for name in USED {
            let template = TEMPLATES
                .get(name)
                .unwrap_or_else(|| panic!("prompts.md has no `## {name}` section"));
            assert!(!template.trim().is_empty(), "`## {name}` is empty");
            assert!(
                !template.contains("```"),
                "`## {name}` kept a fence, so the block was not closed"
            );
        }
    }

    #[test]
    fn headings_inside_a_template_stay_in_the_template() {
        // The sitting prompt asks for `## Bills and Legislation` sections.
        assert!(TEMPLATES["sitting"].contains("## Bills and Legislation"));
        assert!(!TEMPLATES.contains_key("Bills and Legislation"));
    }

    #[test]
    fn a_placeholder_alone_on_a_line_leaves_no_gap_when_empty() {
        let template = "House: {{house}}\n{{stage}}\nDate: {{date}}";
        assert_eq!(
            render_template(
                template,
                &[("house", "Senate"), ("stage", ""), ("date", "2026-11-25")],
                "t"
            ),
            "House: Senate\nDate: 2026-11-25"
        );
        assert_eq!(
            render_template(
                template,
                &[
                    ("house", "Senate"),
                    ("stage", "Stage: Second Reading"),
                    ("date", "2026-11-25")
                ],
                "t"
            ),
            "House: Senate\nStage: Second Reading\nDate: 2026-11-25"
        );
    }

    #[test]
    fn placeholders_inside_a_line_are_substituted() {
        let template = "Bill: {{name}}{{number}}\nHouse: {{house}}";
        assert_eq!(
            render_template(
                template,
                &[
                    ("name", "Finance Bill"),
                    ("number", " (No. 4)"),
                    ("house", "Senate")
                ],
                "t"
            ),
            "Bill: Finance Bill (No. 4)\nHouse: Senate"
        );
    }

    #[test]
    #[should_panic(expected = "which the caller does not supply")]
    fn an_unsupplied_placeholder_panics() {
        render_template("Bill: {{name}}", &[("house", "Senate")], "t");
    }

    #[test]
    #[should_panic(expected = "no prompt named `nope`")]
    fn an_unknown_prompt_panics() {
        render("nope", &[]);
    }
}
