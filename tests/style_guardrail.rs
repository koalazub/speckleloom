use std::fs;
use std::path::{Path, PathBuf};

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

const LEGACY_ALLOWLIST: &[(&str, &str)] = &[];

fn rust_sources(root: &Path) -> TestResult<Vec<PathBuf>> {
    fn visit(directory: &Path, sources: &mut Vec<PathBuf>) -> TestResult<()> {
        let mut entries = Vec::new();
        for entry in fs::read_dir(directory)? {
            entries.push(entry?.path());
        }
        entries.sort();
        for path in entries {
            if path.is_dir() {
                visit(&path, sources)?;
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                sources.push(path);
            }
        }
        Ok(())
    }
    let mut sources = Vec::new();
    visit(root, &mut sources)?;
    Ok(sources)
}

fn is_test_source(relative: &Path) -> bool {
    let components = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>();
    let name = match relative.file_name() {
        Some(name) => name.to_string_lossy().to_string(),
        None => String::new(),
    };
    components.iter().any(|component| component == "tests")
        || components.iter().any(|component| component == "bin")
        || name == "tests.rs"
        || name.ends_with("_tests.rs")
        || name.contains("tests_part")
}

fn production_lines(source: &str) -> Vec<(usize, &str)> {
    let lines = source.lines().collect::<Vec<_>>();
    let mut end = lines.len();
    for (index, line) in lines.iter().enumerate() {
        if line.trim() != "#[cfg(test)]" {
            continue;
        }
        let next = lines
            .iter()
            .skip(index + 1)
            .find(|line| !line.trim().is_empty())
            .map(|line| line.trim());
        if next.is_some_and(|line| line.starts_with("mod ")) {
            end = index;
            break;
        }
    }
    lines
        .into_iter()
        .take(end)
        .enumerate()
        .map(|(index, line)| (index + 1, line))
        .collect()
}

fn numeric_token_value(literal: &str) -> f64 {
    let token = literal
        .chars()
        .take_while(|character| character.is_ascii_digit() || matches!(character, '.' | '_'))
        .filter(|character| *character != '_')
        .collect::<String>();
    match token.parse::<f64>() {
        Ok(value) => value,
        Err(_) => f64::NAN,
    }
}

fn numeric_px_violation(line: &str) -> Option<String> {
    let byte_length = line.len();
    let mut start = 0;
    while start < byte_length {
        let tail = line.get(start..)?;
        let offset = tail.find("px(")?;
        let index = start + offset;
        let preceding = line
            .get(..index)
            .and_then(|prefix| prefix.chars().next_back());
        let function_call = match preceding {
            Some(character) => {
                !character.is_ascii_alphanumeric() && character != '_' && character != '.'
            }
            None => true,
        };
        let argument_start = index + 3;
        if function_call {
            let argument = line.get(argument_start..)?.trim_start();
            let negative = argument.starts_with('-');
            let literal = if negative {
                match argument.strip_prefix('-') {
                    Some(value) => value,
                    None => argument,
                }
            } else {
                argument
            };
            if literal
                .chars()
                .next()
                .is_some_and(|character| character.is_ascii_digit())
                && numeric_token_value(literal) != 0.0
            {
                let snippet = match line.get(index..).and_then(|slice| slice.split(')').next()) {
                    Some(inner) => format!("{inner})"),
                    None => "px(".to_owned(),
                };
                return Some(snippet);
            }
        }
        start = argument_start;
        if start >= byte_length {
            break;
        }
    }
    None
}

fn literal_rem_rems_violation(line: &str) -> Option<String> {
    let byte_length = line.len();
    let mut start = 0;
    while start < byte_length {
        let tail = line.get(start..)?;
        let offset = tail.find("rems(")?;
        let index = start + offset;
        let preceding = line
            .get(..index)
            .and_then(|prefix| prefix.chars().next_back());
        let function_call = match preceding {
            Some(character) => {
                !character.is_ascii_alphanumeric() && character != '_' && character != '.'
            }
            None => true,
        };
        let argument_start = index + 5;
        if function_call {
            let argument = line.get(argument_start..)?.trim_start();
            let negative = argument.starts_with('-');
            let literal = if negative {
                match argument.strip_prefix('-') {
                    Some(value) => value,
                    None => argument,
                }
            } else {
                argument
            };
            if literal
                .chars()
                .next()
                .is_some_and(|character| character.is_ascii_digit())
                && numeric_token_value(literal) != 0.0
            {
                let snippet = match line.get(index..).and_then(|slice| slice.split(')').next()) {
                    Some(inner) => format!("{inner})"),
                    None => "rems(".to_owned(),
                };
                return Some(snippet);
            }
        }
        start = argument_start;
        if start >= byte_length {
            break;
        }
    }
    None
}

fn literal_rem_multiplier_violation(line: &str) -> Option<String> {
    let byte_length = line.len();
    let mut search = 0;
    while search < byte_length {
        let tail = line.get(search..)?;
        let offset = tail.find("rem")?;
        let index = search + offset;
        let preceding = line
            .get(..index)
            .and_then(|prefix| prefix.chars().next_back());
        let following = line
            .get(index + 3..)
            .and_then(|suffix| suffix.chars().next());
        let standalone = preceding
            .is_none_or(|character| !character.is_ascii_alphanumeric() && character != '_')
            && following
                .is_none_or(|character| !character.is_ascii_alphanumeric() && character != '_');
        if standalone {
            let rest = line.get(index + 3..)?.trim_start();
            if let Some(after_star) = rest.strip_prefix('*') {
                let argument = after_star.trim_start();
                let negative = argument.starts_with('-');
                let literal = if negative {
                    match argument.strip_prefix('-') {
                        Some(value) => value,
                        None => argument,
                    }
                } else {
                    argument
                };
                if literal
                    .chars()
                    .next()
                    .is_some_and(|character| character.is_ascii_digit())
                    && numeric_token_value(literal) != 0.0
                {
                    let end = match line.get(index..).and_then(|slice| slice.find([',', ';'])) {
                        Some(offset) => index + offset + 1,
                        None => line.len(),
                    };
                    let snippet = line.get(index..end)?.trim().to_owned();
                    return Some(snippet);
                }
            }
        }
        search = index + 3;
        if search >= byte_length {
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
        let tail = line.get(start..)?;
        let offset = tail.find("rgb")?;
        let index = start + offset;
        let preceded_by_identifier = line
            .get(..index)
            .and_then(|prefix| prefix.chars().next_back())
            .is_some_and(|character| character.is_ascii_alphanumeric() || character == '_');
        if !preceded_by_identifier {
            for prefix in ["rgb(", "rgba("] {
                if let Some(after_prefix) = line
                    .get(index..)
                    .and_then(|slice| slice.strip_prefix(prefix))
                {
                    let argument = after_prefix.trim_start();
                    if argument
                        .chars()
                        .next()
                        .is_some_and(|character| character.is_ascii_digit())
                    {
                        let snippet =
                            match line.get(index..).and_then(|slice| slice.split(')').next()) {
                                Some(inner) => format!("{inner})"),
                                None => prefix.to_owned(),
                            };
                        return Some(snippet);
                    }
                }
            }
        }
        start = index + 3;
        if start >= byte_length {
            break;
        }
    }
    None
}

fn named_color_violation(line: &str) -> Option<String> {
    for constructor in ["white(", "black(", "hsla(", "hsl("] {
        let mut start = 0;
        while start < line.len() {
            let Some(tail) = line.get(start..) else {
                break;
            };
            let Some(offset) = tail.find(constructor) else {
                break;
            };
            let index = start + offset;
            let preceded_by_identifier = line
                .get(..index)
                .and_then(|prefix| prefix.chars().next_back())
                .is_some_and(|character| character.is_ascii_alphanumeric() || character == '_');
            if !preceded_by_identifier {
                let snippet = match line.get(index..).and_then(|slice| slice.split(')').next()) {
                    Some(inner) => format!("{inner})"),
                    None => constructor.to_owned(),
                };
                return Some(snippet);
            }
            start = index + constructor.len();
            if start >= line.len() {
                break;
            }
        }
    }
    None
}

fn literal_font_violation(line: &str) -> Option<String> {
    let offset = line.find("font_family(")?;
    let argument = line.get(offset + "font_family(".len()..)?.trim_start();
    if argument.starts_with('"') || argument.starts_with('\'') {
        line.get(offset..).map(str::to_owned)
    } else {
        None
    }
}

#[test]
fn app_ui_styles_use_rem_tokens_palette_and_font_tokens() -> TestResult<()> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src = manifest.join("src");
    let mut allowlist_used = vec![false; LEGACY_ALLOWLIST.len()];
    let mut violations = Vec::new();
    for path in rust_sources(&src)? {
        let relative = path.strip_prefix(manifest)?;
        if is_test_source(relative) {
            continue;
        }
        let relative_text = relative.to_string_lossy().replace('\\', "/");
        let source = fs::read_to_string(&path)?;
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
                match allowed_index {
                    Some(index) => {
                        if let Some(used) = allowlist_used.get_mut(index) {
                            *used = true;
                        }
                    }
                    None => {
                        violations.push(format!("{relative_text}:{line_number}: {rule}"));
                    }
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "style guardrail violations (use rem tokens, palette roles and font tokens):\n{}",
        violations.join("\n")
    );
    for (entry, used) in LEGACY_ALLOWLIST.iter().zip(allowlist_used) {
        assert!(
            used,
            "stale style guardrail allowlist entry: {entry:?}"
        );
    }
    Ok(())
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
