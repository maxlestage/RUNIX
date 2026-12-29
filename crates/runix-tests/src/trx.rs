//! What `dotnet test --logger trx` writes: the results of the tests, and beside them, by
//! their id, the class each is of.

use std::collections::HashMap;
use std::time::Duration;

use quick_xml::Reader;
use quick_xml::events::Event;

use crate::{Outcome, TestCase, attribute};

/// `00:00:01.0310000`, or `1.00:00:00` beyond a day.
fn duration(text: &str) -> Option<Duration> {
    let mut parts = text.rsplitn(3, ':');
    let seconds: f64 = parts.next()?.parse().ok()?;
    let minutes: f64 = parts.next()?.parse().ok()?;
    let hours = parts.next()?;
    let (days, hours) = hours.split_once('.').unwrap_or(("0", hours));
    let hours = days.parse::<f64>().ok()? * 24.0 + hours.parse::<f64>().ok()?;
    Duration::try_from_secs_f64(hours * 3600.0 + minutes * 60.0 + seconds).ok()
}

/// The tests of a report.
pub fn parse(xml: &str) -> Result<Vec<TestCase>, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    // Each with the id of its test.
    let mut cases: Vec<(String, TestCase)> = Vec::new();
    let mut classes: HashMap<String, String> = HashMap::new();
    let (mut test, mut in_result, mut in_message) = (String::new(), false, false);
    let mut root = false;
    loop {
        let event = reader.read_event().map_err(|e| {
            let at = reader.error_position();
            format!("not a TRX report: {e} (at byte {at})")
        })?;
        match event {
            Event::Start(tag) | Event::Empty(tag) if tag.name().as_ref() == "TestRun" => {
                root = true;
                drop(tag);
            }
            Event::Start(ref tag) | Event::Empty(ref tag)
                if tag.name().as_ref() == "UnitTestResult" =>
            {
                in_result = matches!(event, Event::Start(_));
                let outcome = match attribute(tag, "outcome").as_deref() {
                    Some("Passed" | "PassedButRunAborted" | "Warning" | "Completed") => {
                        Outcome::Passed
                    }
                    Some("NotExecuted" | "NotRunnable" | "Inconclusive" | "Pending") => {
                        Outcome::Skipped
                    }
                    // Not said is an error; so are a timeout, an abort.
                    _ => Outcome::Failed,
                };
                let took = attribute(tag, "duration");
                let case = TestCase {
                    flaky: None,
                    tried_again: false,
                    suite: String::new(),
                    name: attribute(tag, "testName").unwrap_or_default(),
                    outcome,
                    duration: took.and_then(|d| duration(&d)).unwrap_or_default(),
                    message: None,
                    file: None,
                };
                cases.push((attribute(tag, "testId").unwrap_or_default(), case));
            }
            Event::End(tag) if tag.name().as_ref() == "UnitTestResult" => in_result = false,
            Event::Start(tag) if tag.name().as_ref() == "UnitTest" => {
                test = attribute(&tag, "id").unwrap_or_default();
            }
            Event::Start(tag) | Event::Empty(tag) if tag.name().as_ref() == "TestMethod" => {
                if let Some(class) = attribute(&tag, "className") {
                    // `Shop.CartTests, Shop, Version=1.0.0.0`, as MSTest wrote it.
                    let class = class.split(',').next().unwrap_or_default().to_owned();
                    classes.insert(test.clone(), class);
                }
            }
            Event::Start(tag) if tag.name().as_ref() == "Message" => in_message = in_result,
            Event::End(tag) if tag.name().as_ref() == "Message" => in_message = false,
            Event::Text(text) if in_message => {
                let raw = text.xml10_content();
                if let Some((_, case)) = cases.last_mut()
                    && case.message.is_none()
                    && case.outcome != Outcome::Passed
                {
                    case.message = raw.lines().next().map(str::to_owned);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !root {
        return Err("not a TRX report: no <TestRun>".into());
    }
    let named = |(id, mut case): (String, TestCase)| {
        if let Some(class) = classes.get(&id) {
            let bare = case.name.strip_prefix(class.as_str());
            if let Some(bare) = bare.and_then(|n| n.strip_prefix('.')) {
                case.name = bare.to_owned();
            }
            case.suite = class.clone();
        }
        case
    };
    Ok(cases.into_iter().map(named).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As the .NET SDK 10 wrote it, with xUnit.
    #[test]
    fn what_dotnet_test_writes_is_read() {
        let cases = crate::parse(include_str!("../tests/dotnet.trx")).unwrap();
        let told: Vec<_> = cases.iter().map(|c| (c.name.as_str(), c.outcome)).collect();
        assert_eq!(
            told,
            [
                ("Each(x: 2)", Outcome::Passed),
                ("Breaks", Outcome::Failed),
                ("Each(x: 1)", Outcome::Passed),
                ("Later", Outcome::Skipped),
                ("Adds", Outcome::Passed),
            ]
        );
        assert!(cases.iter().all(|c| c.suite == "Shop.Tests.CartTests"));
        assert_eq!(
            cases[1].message.as_deref(),
            Some("Assert.Equal() Failure: Strings differ")
        );
        assert_eq!(cases[3].message.as_deref(), Some("not today"));
        assert_eq!(cases[4].duration, Duration::from_nanos(35_612_600));
        assert_eq!(duration("1.01:00:02"), Some(Duration::from_secs(90_002)));
        assert_eq!(duration("soon"), None);
    }
}
