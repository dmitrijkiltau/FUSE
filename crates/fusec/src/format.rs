pub fn format_source(src: &str) -> String {
    if src.is_empty() {
        return String::new();
    }
    let mut lines: Vec<String> = Vec::new();
    let mut last_blank = false;
    // Inside a `"""` string the text is data (SQL, HTML, ...): keep it verbatim.
    let mut in_triple = false;
    for raw_line in src.split_terminator('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if in_triple {
            let mut out = normalize_quotes(line, &mut in_triple);
            if !in_triple {
                out.truncate(out.trim_end_matches(|c| c == ' ' || c == '\t').len());
            }
            last_blank = false;
            lines.push(out);
            continue;
        }
        let trimmed = line.trim_end_matches(|c| c == ' ' || c == '\t');
        if trimmed.is_empty() {
            if !last_blank {
                lines.push(String::new());
                last_blank = true;
            }
            continue;
        }
        last_blank = false;
        let mut indent = String::new();
        let mut rest_index = 0;
        for (idx, ch) in trimmed.char_indices() {
            match ch {
                ' ' => {
                    indent.push(' ');
                    rest_index = idx + ch.len_utf8();
                }
                '\t' => {
                    indent.push(' ');
                    rest_index = idx + ch.len_utf8();
                }
                _ => {
                    rest_index = idx;
                    break;
                }
            }
        }
        let rest = &trimmed[rest_index..];
        let mut formatted = if rest.trim_start().starts_with('#') {
            rest.to_string()
        } else {
            let spaced = normalize_field_colon_spacing(rest);
            normalize_quotes(&spaced, &mut in_triple)
        };
        if in_triple {
            // The line ends inside a string: its trailing whitespace is content.
            formatted.push_str(&line[trimmed.len()..]);
        }
        lines.push(format!("{indent}{formatted}"));
    }
    while matches!(lines.last(), Some(line) if line.is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        String::new()
    } else {
        let mut out = lines.join("\n");
        out.push('\n');
        out
    }
}

fn normalize_field_colon_spacing(rest: &str) -> String {
    let mut ident = String::new();
    let mut ident_end = None;
    for (idx, ch) in rest.char_indices() {
        if idx == 0 {
            if is_ident_start(ch) {
                ident.push(ch);
                ident_end = Some(idx + ch.len_utf8());
            } else {
                return rest.to_string();
            }
            continue;
        }
        if is_ident_continue(ch) {
            ident.push(ch);
            ident_end = Some(idx + ch.len_utf8());
        } else {
            break;
        }
    }
    let Some(mut cursor) = ident_end else {
        return rest.to_string();
    };
    while let Some(ch) = rest[cursor..].chars().next() {
        if ch == ' ' || ch == '\t' {
            cursor += ch.len_utf8();
        } else {
            break;
        }
    }
    if !rest[cursor..].starts_with(':') {
        return rest.to_string();
    }
    if rest[cursor..].starts_with("::") {
        return rest.to_string();
    }
    cursor += 1;
    while let Some(ch) = rest[cursor..].chars().next() {
        if ch == ' ' || ch == '\t' {
            cursor += ch.len_utf8();
        } else {
            break;
        }
    }
    let tail = &rest[cursor..];
    if tail.is_empty() {
        format!("{ident}:")
    } else {
        format!("{ident}: {tail}")
    }
}

fn normalize_quotes(rest: &str, in_triple: &mut bool) -> String {
    let chars: Vec<char> = rest.chars().collect();
    let triple_at = |i: usize| chars.get(i..i + 3) == Some(&['"', '"', '"'][..]);
    let mut out = String::new();
    let mut i = 0;
    let mut in_double = false;
    let mut escape = false;
    while i < chars.len() {
        let ch = chars[i];
        if *in_triple {
            if ch == '\\' {
                out.push(ch);
                if let Some(&next) = chars.get(i + 1) {
                    out.push(next);
                }
                i += 2;
            } else if triple_at(i) {
                out.push_str("\"\"\"");
                *in_triple = false;
                i += 3;
            } else {
                out.push(ch);
                i += 1;
            }
            continue;
        }
        if in_double {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_double = false;
            }
            out.push(ch);
            i += 1;
            continue;
        }
        if triple_at(i) {
            out.push_str("\"\"\"");
            *in_triple = true;
            i += 3;
            continue;
        }
        if ch == '"' {
            in_double = true;
            out.push(ch);
            i += 1;
            continue;
        }
        if ch == '\'' {
            let mut content = String::new();
            let mut closed = false;
            let mut escaped = false;
            i += 1;
            while i < chars.len() {
                let next = chars[i];
                i += 1;
                if escaped {
                    content.push(next);
                    escaped = false;
                    continue;
                }
                if next == '\\' {
                    escaped = true;
                    content.push(next);
                    continue;
                }
                if next == '\'' {
                    closed = true;
                    break;
                }
                content.push(next);
            }
            // Next to a `"`, the swap could fuse into a `"""` opener or closer.
            let fuses = out.ends_with('"') || chars.get(i) == Some(&'"');
            if closed && !fuses && !content.contains('"') && !content.contains('\\') {
                out.push('"');
                out.push_str(&content);
                out.push('"');
            } else {
                out.push('\'');
                out.push_str(&content);
                if closed {
                    out.push('\'');
                }
            }
            continue;
        }
        out.push(ch);
        i += 1;
    }
    out
}

fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch.is_ascii_alphabetic()
}

fn is_ident_continue(ch: char) -> bool {
    ch == '_' || ch.is_ascii_alphanumeric()
}

#[cfg(test)]
mod tests {
    use super::format_source;

    #[test]
    fn formatter_does_not_add_trailing_space_after_block_colon() {
        let src = r#"fn main():
  transaction:
    if true:
      print("x")
    else:
      print("y")
"#;
        assert_eq!(format_source(src), src);
    }

    #[test]
    fn formatter_keeps_inline_field_spacing_after_colon() {
        let src = r#"type User:
  name:String
  age:   Int
"#;
        let expected = r#"type User:
  name: String
  age: Int
"#;
        assert_eq!(format_source(src), expected);
    }

    #[test]
    fn formatter_keeps_triple_quoted_string_bodies_verbatim() {
        let src = "fn q():\n  let s = \"\"\"select a,  \n\n\n\tcoalesce(nullif(u.x, ''), y) as z\n  name:Int\n  # not a comment\n  \"\"\"\n  let t = 'ok'\n";
        let expected = "fn q():\n  let s = \"\"\"select a,  \n\n\n\tcoalesce(nullif(u.x, ''), y) as z\n  name:Int\n  # not a comment\n  \"\"\"\n  let t = \"ok\"\n";
        assert_eq!(format_source(src), expected);
        assert_eq!(format_source(expected), expected);
    }

    #[test]
    fn formatter_formats_code_after_closing_triple_quote() {
        let src = "let s = f(\"\"\"a\n'b'\"\"\", 'c')   \n";
        let expected = "let s = f(\"\"\"a\n'b'\"\"\", \"c\")\n";
        assert_eq!(format_source(src), expected);
    }
}
