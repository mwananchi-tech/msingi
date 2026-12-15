//! The prompt templates in `prompts/`, one file each, filled in by their
//! callers.
//!
//! Prose lives in the markdown files so a prompt can be read and edited as
//! text, not as a `format!` string in Rust. This module only embeds those
//! files and substitutes values; it holds no prompt of its own.
//!
//! The rules are the ones `prompts/README.md` documents: a file is the
//! template as sent; `{{placeholder}}` is filled by the caller; a line that is
//! only a placeholder disappears when its value is empty, which is how
//! optional lines are written.

/// Every template, by name. The name is the file's name without `.md`.
const TEMPLATES: [(&str, &str); 7] = [
    (
        "member-contribution",
        include_str!("../prompts/member-contribution.md"),
    ),
    (
        "topic-appearance",
        include_str!("../prompts/topic-appearance.md"),
    ),
    (
        "bill-appearance",
        include_str!("../prompts/bill-appearance.md"),
    ),
    ("bill-journey", include_str!("../prompts/bill-journey.md")),
    ("sitting", include_str!("../prompts/sitting.md")),
    (
        "news-relevance",
        include_str!("../prompts/news-relevance.md"),
    ),
    (
        "committee-report",
        include_str!("../prompts/committee-report.md"),
    ),
];

/// The template called `name`, without the newlines that end its file.
fn template(name: &str) -> Option<&'static str> {
    TEMPLATES
        .iter()
        .find(|(candidate, _)| *candidate == name)
        .map(|(_, text)| text.trim_matches('\n'))
}

/// Fill in `name` with `vars` and return the prompt.
///
/// Panics when `prompts/` has no such prompt, or when the template names a
/// placeholder that `vars` does not carry: both are programming errors that a
/// test should catch before a run, and a wrong prompt should never reach a model.
pub(crate) fn render(name: &str, vars: &[(&str, &str)]) -> String {
    let Some(template) = template(name) else {
        panic!(
            "no prompt named `{name}` in prompts/; it has: {:?}",
            TEMPLATES.iter().map(|(name, _)| *name).collect::<Vec<_>>()
        );
    };
    render_template(template, vars, name)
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

    /// The prompts the pipeline renders. A renamed or missing file fails here
    /// rather than at run time.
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
            let text = template(name).unwrap_or_else(|| panic!("prompts/ has no `{name}.md`"));
            assert!(!text.trim().is_empty(), "`{name}.md` is empty");
        }
    }

    #[test]
    fn every_prompt_file_is_embedded() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("prompts");
        for entry in std::fs::read_dir(&dir).expect("prompts/ is readable") {
            let path = entry.expect("readable entry").path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name == "README.md" {
                continue;
            }
            let stem = name
                .strip_suffix(".md")
                .unwrap_or_else(|| panic!("prompts/{name} is not a .md file"));
            assert!(
                template(stem).is_some(),
                "prompts/{name} is not in TEMPLATES, so nothing can render it"
            );
        }
    }

    #[test]
    fn headings_inside_a_template_stay_in_the_template() {
        // The sitting prompt asks the model for `## Bills and Legislation`.
        assert!(
            template("sitting")
                .unwrap()
                .contains("## Bills and Legislation")
        );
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
