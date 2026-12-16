use std::fs;
use std::path::{Path, PathBuf};

const LEGACY_ALLOWLIST: &[(&str, &str)] = &[];

fn rust_sources(root: &Path) -> Vec<PathBuf> {
    fn visit(directory: &Path, sources: &mut Vec<PathBuf>) {
        let mut entries = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                visit(&path, sources);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                sources.push(path);
            }
        }
    }
    let mut sources = Vec::new();
    visit(root, &mut sources);
    sources
}

fn is_test_source(relative: &Path) -> bool {
    let components = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>();
    let name = relative
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    components.iter().any(|component| component == "tests")
        || components.iter().any(|component| component == "bin")
        || name == "tests.rs"
        || name.ends_with("_tests.rs")
        || name.contains("tests_part")
}

fn production_lines(source: &str) -> Vec<(usize, &str)> {
    let lines = source.lines().collect::<Vec<_>>();
    let mut end = lines.len();
    for index in 0..lines.len() {
        if lines[index].trim() != "#[cfg(test)]" {
            continue;
        }
        let next = lines[index + 1..]
            .iter()
            .find(|line| !line.trim().is_empty())
            .map(|line| line.trim());
        if next.is_some_and(|line| line.starts_with("mod ")) {
            end = index;
            break;
        }
    }
    lines[..end]
        .iter()
        .enumerate()
        .map(|(index, line)| (index + 1, *line))
        .collect()
}

fn numeric_token_value(literal: &str) -> f64 {
    literal
        .chars()
        .take_while(|character| character.is_ascii_digit() || matches!(character, '.' | '_'))
        .filter(|character| *character != '_')
        .collect::<String>()
        .parse::<f64>()
        .unwrap_or(f64::NAN)
}

fn numeric_px_violation(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let mut start = 0;
    while let Some(offset) = line[start..].find("px(") {
        let index = start + offset;
        let preceding = line[..index].chars().next_back();
        let function_call = preceding.is_none_or(|character| {
            !character.is_ascii_alphanumeric() && character != '_' && character != '.'
        });
        let argument_start = index + 3;
        if function_call {
            let argument = line[argument_start..].trim_start();
            let negative = argument.starts_with('-');
            let literal = if negative { &argument[1..] } else { argument };
            if literal
                .chars()
                .next()
                .is_some_and(|character| character.is_ascii_digit())
            {
                if numeric_token_value(literal) != 0.0 {
                    let snippet = line[index..]
                        .split(')')
                        .next()
                        .map(|inner| format!("{inner})"))
                        .unwrap_or_else(|| "px(".to_owned());
                    return Some(snippet);
                }
            }
        }
        start = argument_start;
        if start >= bytes.len() {
            break;
        }
    }
    None
}

fn literal_rem_rems_violation(line: &str) -> Option<String> {
    let mut start = 0;
    while let Some(offset) = line[start..].find("rems(") {
        let index = start + offset;
        let preceding = line[..index].chars().next_back();
        let function_call = preceding.is_none_or(|character| {
            !character.is_ascii_alphanumeric() && character != '_' && character != '.'
        });
        let argument_start = index + 5;
        if function_call {
            let argument = line[argument_start..].trim_start();
            let negative = argument.starts_with('-');
            let literal = if negative { &argument[1..] } else { argument };
            if literal
                .chars()
                .next()
                .is_some_and(|character| character.is_ascii_digit())
                && numeric_token_value(literal) != 0.0
            {
                let snippet = line[index..]
                    .split(')')
                    .next()
                    .map(|inner| format!("{inner})"))
                    .unwrap_or_else(|| "rems(".to_owned());
                return Some(snippet);
            }
        }
        start = argument_start;
        if start >= line.len() {
            break;
        }
    }
    None
}

fn literal_rem_multiplier_violation(line: &str) -> Option<String> {
    let mut search = 0;
    while let Some(offset) = line[search..].find("rem") {
        let index = search + offset;
        let preceding = line[..index].chars().next_back();
        let following = line[index + 3..].chars().next();
        let standalone = preceding
            .is_none_or(|character| !character.is_ascii_alphanumeric() && character != '_')
            && following
                .is_none_or(|character| !character.is_ascii_alphanumeric() && character != '_');
        if standalone {
            let rest = line[index + 3..].trim_start();
            if let Some(after_star) = rest.strip_prefix('*') {
                let argument = after_star.trim_start();
                let negative = argument.starts_with('-');
                let literal = if negative { &argument[1..] } else { argument };
                if literal
                    .chars()
                    .next()
                    .is_some_and(|character| character.is_ascii_digit())
                    && numeric_token_value(literal) != 0.0
                {
                    let end = line[index..]
                        .find(|character: char| character == ',' || character == ';')
                        .map(|offset| index + offset + 1)
                        .unwrap_or(line.len());
                    return Some(line[index..end].trim().to_owned());
                }
            }
        }
        search = index + 3;
        if search >= line.len() {
            break;
        }
    }
    None
}

fn literal_rem_violation(line: &str) -> Option<String> {
    literal_rem_rems_violation(line).or_else(|| literal_rem_multiplier_violation(line))
}

fn literal_color_violation(line: &str) -> Option<String> {
    let byte_length = line.len();
    let mut start = 0;
    while start < byte_length {
        let Some(offset) = line[start..].find("rgb") else {
            break;
        };
        let index = start + offset;
        let preceded_by_identifier = line[..index]
            .chars()
            .next_back()
            .is_some_and(|character| character.is_ascii_alphanumeric() || character == '_');
        if !preceded_by_identifier {
            for prefix in ["rgb(", "rgba("] {
                if line[index..].starts_with(prefix) {
                    let argument = line[index + prefix.len()..].trim_start();
                    if argument
                        .chars()
                        .next()
                        .is_some_and(|character| character.is_ascii_digit())
                    {
                        let snippet = line[index..]
                            .split(')')
                            .next()
                            .map(|inner| format!("{inner})"))
                            .unwrap_or_else(|| prefix.to_owned());
                        return Some(snippet);
                    }
                }
            }
        }
        start = index + 3;
    }
    None
}

fn named_color_violation(line: &str) -> Option<String> {
    for constructor in ["white(", "black(", "hsla(", "hsl("] {
        let mut start = 0;
        while let Some(offset) = line[start..].find(constructor) {
            let index = start + offset;
            let preceded_by_identifier = line[..index]
                .chars()
                .next_back()
                .is_some_and(|character| character.is_ascii_alphanumeric() || character == '_');
            if !preceded_by_identifier {
                let snippet = line[index..]
                    .split(')')
                    .next()
                    .map(|inner| format!("{inner})"))
                    .unwrap_or_else(|| constructor.to_owned());
                return Some(snippet);
            }
            start = index + constructor.len();
        }
    }
    None
}

fn literal_font_violation(line: &str) -> Option<String> {
    let offset = line.find("font_family(")?;
    let argument = line[offset + "font_family(".len()..].trim_start();
    if argument.starts_with('"') || argument.starts_with('\'') {
        Some(line[offset..].to_owned())
    } else {
        None
    }
}

#[test]
fn app_ui_styles_use_rem_tokens_palette_and_font_tokens() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src = manifest.join("src");
    let mut allowlist_used = vec![false; LEGACY_ALLOWLIST.len()];
    let mut violations = Vec::new();
    for path in rust_sources(&src) {
        let relative = path.strip_prefix(manifest).unwrap();
        if is_test_source(relative) {
            continue;
        }
        let relative_text = relative.to_string_lossy().replace('\\', "/");
        let source = fs::read_to_string(&path).unwrap();
        for (line_number, line) in production_lines(&source) {
            for rule in [
                numeric_px_violation(line),
                literal_rem_violation(line),
                literal_color_violation(line),
                named_color_violation(line),
                literal_font_violation(line),
            ]
            .into_iter()
            .flatten()
            {
                let allowed_index = LEGACY_ALLOWLIST.iter().position(|(allowed_path, snippet)| {
                    *allowed_path == relative_text && line.contains(snippet)
                });
                if let Some(index) = allowed_index {
                    allowlist_used[index] = true;
                } else {
                    violations.push(format!("{relative_text}:{line_number}: {rule}"));
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "style guardrail violations (use rem tokens, palette roles and font tokens):\n{}",
        violations.join("\n")
    );
    for (index, used) in allowlist_used.into_iter().enumerate() {
        assert!(
            used,
            "stale style guardrail allowlist entry: {:?}",
            LEGACY_ALLOWLIST[index]
        );
    }
}

#[test]
fn guardrail_rejects_literal_style_metrics_and_named_colors() {
    assert_eq!(
        numeric_px_violation("    .line_height(px(26.))"),
        Some("px(26.)".to_owned())
    );
    assert_eq!(numeric_px_violation("    .line_height(px(0.))"), None);
    assert_eq!(
        numeric_px_violation("    point(px(bounds.origin.x), px(0.))"),
        None
    );
    assert_eq!(
        literal_rem_violation("    .border(rems(0.0625))"),
        Some("rems(0.0625)".to_owned())
    );
    assert_eq!(
        literal_rem_violation("    .min_h(rems(2.25))"),
        Some("rems(2.25)".to_owned())
    );
    assert_eq!(
        literal_rem_violation("    let rail = rem * 0.125;"),
        Some("rem * 0.125;".to_owned())
    );
    assert_eq!(
        literal_rem_violation("    .border(rems(HAIRLINE_REM))"),
        None
    );
    assert_eq!(literal_rem_violation("    .min_h(rems(0.0))"), None);
    assert_eq!(
        literal_rem_violation("    let line = rem * ui_design::NEEDLE_STROKE_WIDTH_REM;"),
        None
    );
    assert_eq!(
        named_color_violation("    .text_color(white())"),
        Some("white()".to_owned())
    );
    assert_eq!(
        named_color_violation("    .bg(black())"),
        Some("black()".to_owned())
    );
    assert_eq!(
        named_color_violation("    .bg(hsla(0.5, 0.5, 0.5, 1.0))"),
        Some("hsla(0.5, 0.5, 0.5, 1.0)".to_owned())
    );
    assert_eq!(named_color_violation("    .bg(transparent_black())"), None);
    assert_eq!(named_color_violation("    .bg(rgb(palette.inset))"), None);
    assert_eq!(
        literal_color_violation("    .bg(gpui::rgba(0x0000_0000))"),
        Some("rgba(0x0000_0000)".to_owned())
    );
    assert_eq!(
        literal_color_violation("    .bg(rgb(255, 255, 255))"),
        Some("rgb(255, 255, 255)".to_owned())
    );
    assert_eq!(literal_color_violation("    .bg(rgb(palette.inset))"), None);
}
