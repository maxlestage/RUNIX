//! Durations (`30m`, `1h30m`, `45s`, `30d`) and sizes (`512MB`, `8GB`) of a workflow.

/// A duration in seconds: one or more numbers, each followed by `d`, `h`, `m` or `s`.
pub fn parse_duration(text: &str) -> Result<u64, String> {
    let text = text.trim();
    let mut total: u64 = 0;
    let mut number = String::new();
    let mut parts = 0;
    for c in text.chars() {
        if c.is_ascii_digit() {
            number.push(c);
            continue;
        }
        let unit = match c {
            'd' => 86_400,
            'h' => 3600,
            'm' => 60,
            's' => 1,
            _ => {
                return Err(format!(
                    "`{text}` is not a duration: use d, h, m and s, e.g. 30m, 1h30m or 30d"
                ));
            }
        };
        let value: u64 = number
            .parse()
            .map_err(|_| format!("`{text}` is not a duration: a number must come before `{c}`"))?;
        total = total.saturating_add(value.saturating_mul(unit));
        number.clear();
        parts += 1;
    }
    if !number.is_empty() || parts == 0 {
        return Err(format!(
            "`{text}` is not a duration: give a unit, e.g. 30m or 1h30m"
        ));
    }
    if total == 0 {
        return Err(format!("`{text}`: a duration must be longer than zero"));
    }
    Ok(total)
}

/// `bytes` as a size of a workflow, never less: `4GB`, `1536MB`.
pub fn size_text(bytes: u64) -> String {
    for (unit, factor) in [("TB", 1u64 << 40), ("GB", 1 << 30), ("MB", 1 << 20)] {
        if bytes >= factor && bytes.is_multiple_of(factor) {
            return format!("{}{unit}", bytes / factor);
        }
    }
    format!("{}KB", bytes.div_ceil(1 << 10).max(1))
}

/// A size in bytes: a number followed by `KB`, `MB`, `GB` or `TB` (powers of 1024).
pub fn parse_size(text: &str) -> Result<u64, String> {
    let text = text.trim();
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .ok_or_else(|| format!("`{text}` is not a size: give a unit, e.g. 512MB or 8GB"))?;
    let (number, unit) = text.split_at(split);
    let value: u64 = number
        .parse()
        .map_err(|_| format!("`{text}` is not a size: it must start with a number"))?;
    let factor: u64 = match unit.trim().to_ascii_uppercase().as_str() {
        "KB" => 1 << 10,
        "MB" => 1 << 20,
        "GB" => 1 << 30,
        "TB" => 1 << 40,
        _ => return Err(format!("`{text}` is not a size: use KB, MB, GB or TB")),
    };
    if value == 0 {
        return Err(format!("`{text}`: a size must be larger than zero"));
    }
    Ok(value.saturating_mul(factor))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("30m"), Ok(1800));
        assert_eq!(parse_duration("1h30m"), Ok(5400));
        assert_eq!(parse_duration("45s"), Ok(45));
        assert!(parse_duration("30").is_err());
        assert!(parse_duration("m").is_err());
        assert!(parse_duration("0m").is_err());
        assert!(parse_duration("3 days").is_err());
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("8GB"), Ok(8 << 30));
        assert_eq!(parse_size("512mb"), Ok(512 << 20));
        assert!(parse_size("8").is_err());
        assert!(parse_size("GB").is_err());
        assert!(parse_size("8 PB").is_err());
        assert!(parse_size("0GB").is_err());
        for (bytes, text) in [(4 << 30, "4GB"), (1536 << 20, "1536MB"), (1025, "2KB")] {
            assert_eq!(size_text(bytes), text);
        }
    }
}
