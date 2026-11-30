//! A small YAML highlighter for the workflow samples: comments, keys, strings, numbers,
//! `${{ expressions }}` and list dashes, one `<span class="ln">` per line.

fn escape(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}

fn span(class: &str, text: &str, out: &mut String) {
    out.push_str("<span class=\"");
    out.push_str(class);
    out.push_str("\">");
    escape(text, out);
    out.push_str("</span>");
}

/// A scalar value: a quoted string, a number, a keyword, a flow list or plain text.
fn value(text: &str, out: &mut String) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        escape(text, out);
    } else if trimmed.contains("${{") || trimmed.starts_with('"') || trimmed.starts_with('\'') {
        span("y-str", text, out);
    } else if matches!(trimmed, "true" | "false" | "null")
        || trimmed.chars().next().is_some_and(|c| c.is_ascii_digit())
    {
        span("y-num", text, out);
    } else if trimmed.starts_with('[') {
        for part in text.split_inclusive(['[', ']', ',']) {
            let (word, mark) = match part.char_indices().next_back() {
                Some((at, '[' | ']' | ',')) => part.split_at(at),
                _ => (part, ""),
            };
            if !word.is_empty() {
                span("y-val", word, out);
            }
            span("y-punct", mark, out);
        }
    } else {
        span("y-val", text, out);
    }
}

/// The highlighted HTML of a YAML source.
pub fn highlight(source: &str) -> String {
    let mut out = String::with_capacity(source.len() * 3);
    for line in source.lines() {
        out.push_str("<span class=\"ln\">");
        let indent = line.len() - line.trim_start().len();
        out.push_str(&line[..indent]);
        let mut rest = &line[indent..];
        if rest.starts_with('#') {
            span("y-com", rest, &mut out);
            rest = "";
        }
        if let Some(after) = rest.strip_prefix("- ") {
            span("y-punct", "- ", &mut out);
            rest = after;
        }
        // `key: value`, the key being a plain word.
        let key = rest.split_once(':').filter(|(key, after)| {
            !key.is_empty()
                && key
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                && (after.is_empty() || after.starts_with(' '))
        });
        match key {
            Some((key, after)) => {
                span("y-key", key, &mut out);
                span("y-punct", ":", &mut out);
                value(after, &mut out);
            }
            None => value(rest, &mut out),
        }
        out.push_str("</span>\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_keys_values_and_expressions() {
        let html = highlight("jobs:\n  - run: cargo test\n  os: \"${{ matrix.os }}\"\n  cpu: 4");
        assert_eq!(html.matches("<span class=\"ln\">").count(), 4);
        assert!(html.contains("<span class=\"y-key\">jobs</span>"));
        assert!(html.contains("<span class=\"y-punct\">- </span><span class=\"y-key\">run</span>"));
        assert!(html.contains("<span class=\"y-val\"> cargo test</span>"));
        assert!(html.contains("<span class=\"y-str\"> &quot;${{ matrix.os }}&quot;</span>"));
        assert!(html.contains("<span class=\"y-num\"> 4</span>"));
    }

    #[test]
    fn every_sample_keeps_its_text() {
        for (_, source) in crate::islands::WORKFLOWS {
            let html = highlight(source);
            let mut text = String::new();
            let mut in_tag = false;
            for c in html.chars() {
                match c {
                    '<' => in_tag = true,
                    '>' => in_tag = false,
                    c if !in_tag => text.push(c),
                    _ => {}
                }
            }
            let text = text
                .replace("&quot;", "\"")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&amp;", "&");
            assert_eq!(text.trim_end(), source);
        }
    }
}
