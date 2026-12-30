//! Conditions of jobs (`if:`): comparisons of `branch`, `tag`, `event`, `parameters.NAME` and
//! `outputs.NAME` (what the jobs before gave) with text, combined with `&&`, `||`, `!` and parentheses. A condition is checked when the
//! workflow is read, so a typo never waits for a pipeline to fail.

use std::collections::BTreeMap;
use std::fmt;

use indexmap::IndexMap;

/// What a condition can test.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Variable {
    Branch,
    Tag,
    Event,
    /// What the project is written in ([`crate::languages`]): it may be several.
    Language,
    /// `parameters.NAME`.
    Parameter(String),
    /// `outputs.NAME`: what a job it depends on gave.
    Output(String),
}

/// What starts one that a job before gave.
const OUTPUT: &str = "outputs.";

impl Variable {
    fn parse(name: &str) -> Option<Variable> {
        match name {
            "branch" => Some(Variable::Branch),
            "tag" => Some(Variable::Tag),
            "event" => Some(Variable::Event),
            "language" => Some(Variable::Language),
            _ => match name.strip_prefix(OUTPUT) {
                Some(name) => Some(Variable::Output(name.to_owned())),
                None => name
                    .strip_prefix(crate::parameters::PREFIX)
                    .map(|name| Variable::Parameter(name.to_owned())),
            },
        }
    }
}

/// What a pipeline was started for.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Context {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// `push`, `pull_request`, `tag`, `cron`, `manual`…
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    /// What the project is written in; `None` when nobody looked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub languages: Option<Vec<String>>,
}

impl Context {
    pub fn is_empty(&self) -> bool {
        *self == Context::default()
    }

    /// With what the project in that folder is written in.
    pub fn of_project(self, root: &std::path::Path) -> Context {
        let found = crate::languages::of_folder(root);
        let named = |(language, _): (&str, String)| language.to_owned();
        Context {
            languages: found.map(|f| f.into_iter().map(named).collect()),
            ..self
        }
    }

    /// The variables that say it, in every step of its jobs.
    pub fn variables(&self) -> Vec<(String, String)> {
        [
            ("RUNIX_BRANCH", &self.branch),
            ("RUNIX_TAG", &self.tag),
            ("RUNIX_EVENT", &self.event),
        ]
        .into_iter()
        .filter_map(|(name, value)| Some((name.to_owned(), value.clone()?)))
        .collect()
    }
}

/// What a condition is read in: what the pipeline was started for, its parameters, and what
/// the jobs before gave, once they ended.
struct Values<'a> {
    context: &'a Context,
    parameters: &'a IndexMap<String, String>,
    outputs: Option<&'a BTreeMap<&'a str, &'a str>>,
}

impl Values<'_> {
    /// Its value, if it has one; `None` when nobody knows yet.
    fn get(&self, variable: &Variable) -> Option<Option<&str>> {
        Some(match variable {
            Variable::Parameter(name) => self.parameters.get(name).map(String::as_str),
            Variable::Branch => self.context.branch.as_deref(),
            Variable::Tag => self.context.tag.as_deref(),
            Variable::Event => self.context.event.as_deref(),
            // Never a value alone: see `is_written_in`.
            Variable::Language => None,
            Variable::Output(name) => self.outputs?.get(name.as_str()).copied(),
        })
    }
}

/// A side of a comparison.
#[derive(Clone, Debug, PartialEq)]
pub enum Operand {
    Variable(Variable),
    Text(String),
}

/// A checked condition.
#[derive(Clone, Debug, PartialEq)]
pub enum Condition {
    Bool(bool),
    /// True when the variable has a value; a parameter or an output, neither empty nor `false`.
    Set(Variable),
    Equal(Operand, Operand),
    NotEqual(Operand, Operand),
    Not(Box<Condition>),
    And(Box<Condition>, Box<Condition>),
    Or(Box<Condition>, Box<Condition>),
}

impl Condition {
    /// Whether it holds, before any job ended; `None` when that depends on what one gives.
    pub fn eval(&self, context: &Context, parameters: &IndexMap<String, String>) -> Option<bool> {
        let holds = self.holds(&Values {
            context,
            parameters,
            outputs: None,
        });
        // Of a project nobody could look at: it runs.
        holds.or_else(|| self.outputs().is_empty().then_some(true))
    }

    /// Whether it holds, once the jobs before gave `outputs`.
    pub fn eval_with(
        &self,
        context: &Context,
        parameters: &IndexMap<String, String>,
        outputs: &BTreeMap<&str, &str>,
    ) -> bool {
        self.holds(&Values {
            context,
            parameters,
            outputs: Some(outputs),
        }) != Some(false)
    }

    /// Whether it asks what the project is written in.
    pub fn asks_language(&self) -> bool {
        self.variables().contains(&&Variable::Language)
    }

    /// The parameters it tests.
    pub fn parameters(&self) -> Vec<&str> {
        let named = self.variables().into_iter().filter_map(|v| match v {
            Variable::Parameter(name) => Some(name.as_str()),
            _ => None,
        });
        named.collect()
    }

    /// The outputs it tests.
    pub fn outputs(&self) -> Vec<&str> {
        let named = self.variables().into_iter().filter_map(|v| match v {
            Variable::Output(name) => Some(name.as_str()),
            _ => None,
        });
        named.collect()
    }

    fn variables(&self) -> Vec<&Variable> {
        fn of(operand: &Operand) -> Option<&Variable> {
            match operand {
                Operand::Variable(v) => Some(v),
                Operand::Text(_) => None,
            }
        }
        match self {
            Condition::Bool(_) => Vec::new(),
            Condition::Set(v) => vec![v],
            Condition::Equal(a, b) | Condition::NotEqual(a, b) => {
                [of(a), of(b)].into_iter().flatten().collect()
            }
            Condition::Not(c) => c.variables(),
            Condition::And(a, b) | Condition::Or(a, b) => [a.variables(), b.variables()].concat(),
        }
    }

    fn holds(&self, values: &Values<'_>) -> Option<bool> {
        fn value<'a>(values: &'a Values<'_>, operand: &'a Operand) -> Option<Option<&'a str>> {
            match operand {
                Operand::Variable(v) => values.get(v),
                Operand::Text(t) => Some(Some(t)),
            }
        }
        Some(match self {
            Condition::Bool(b) => *b,
            Condition::Set(v @ (Variable::Parameter(_) | Variable::Output(_))) => {
                values.get(v)?.is_some_and(|v| !matches!(v, "" | "false"))
            }
            Condition::Set(v) => values.get(v)?.is_some(),
            Condition::Equal(Operand::Variable(Variable::Language), Operand::Text(t)) => {
                values.context.languages.as_ref()?.contains(t)
            }
            Condition::NotEqual(Operand::Variable(Variable::Language), Operand::Text(t)) => {
                !values.context.languages.as_ref()?.contains(t)
            }
            Condition::Equal(a, b) => value(values, a)? == value(values, b)?,
            Condition::NotEqual(a, b) => value(values, a)? != value(values, b)?,
            Condition::Not(c) => !c.holds(values)?,
            // One side may decide alone.
            Condition::And(a, b) => match (a.holds(values), b.holds(values)) {
                (Some(false), _) | (_, Some(false)) => false,
                (a, b) => a? && b?,
            },
            Condition::Or(a, b) => match (a.holds(values), b.holds(values)) {
                (Some(true), _) | (_, Some(true)) => true,
                (a, b) => a? || b?,
            },
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Ident(String),
    Text(String),
    Eq,
    Ne,
    And,
    Or,
    Not,
    Open,
    Close,
}

impl fmt::Display for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Token::Ident(s) => f.write_str(s),
            Token::Text(s) => write!(f, "\"{s}\""),
            Token::Eq => f.write_str("=="),
            Token::Ne => f.write_str("!="),
            Token::And => f.write_str("&&"),
            Token::Or => f.write_str("||"),
            Token::Not => f.write_str("!"),
            Token::Open => f.write_str("("),
            Token::Close => f.write_str(")"),
        }
    }
}

fn tokens(text: &str) -> Result<Vec<Token>, String> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(&c) = chars.peek() {
        match c {
            ' ' | '\t' => {
                chars.next();
            }
            '(' => {
                chars.next();
                out.push(Token::Open);
            }
            ')' => {
                chars.next();
                out.push(Token::Close);
            }
            '"' | '\'' => {
                chars.next();
                let mut s = String::new();
                loop {
                    match chars.next() {
                        Some(q) if q == c => break,
                        Some(ch) => s.push(ch),
                        None => return Err(format!("a text started with {c} is never closed")),
                    }
                }
                out.push(Token::Text(s));
            }
            '=' | '!' | '&' | '|' => {
                chars.next();
                let next = chars.peek().copied();
                let token = match (c, next) {
                    ('=', Some('=')) => Token::Eq,
                    ('!', Some('=')) => Token::Ne,
                    ('&', Some('&')) => Token::And,
                    ('|', Some('|')) => Token::Or,
                    ('!', _) => {
                        out.push(Token::Not);
                        continue;
                    }
                    _ => return Err(format!("unexpected `{c}`: use ==, !=, && or ||")),
                };
                chars.next();
                out.push(token);
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let mut s = String::new();
                while let Some(&ch) = chars.peek() {
                    if ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' {
                        s.push(ch);
                        chars.next();
                    } else {
                        break;
                    }
                }
                out.push(Token::Ident(s));
            }
            other => return Err(format!("unexpected `{other}`")),
        }
    }
    Ok(out)
}

/// The most words and operators of a condition, and the most `!` and parentheses one in
/// another: each is a call in the one before when it is read, evaluated or dropped, and a
/// workflow anyone may write must not take the stack of a server that reads it.
const MOST_TOKENS: usize = 1000;
const MOST_NESTED: usize = 50;

struct Parser {
    tokens: Vec<Token>,
    at: usize,
    nested: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.at).cloned();
        self.at += 1;
        token
    }

    fn or(&mut self) -> Result<Condition, String> {
        let mut left = self.and()?;
        while self.peek() == Some(&Token::Or) {
            self.next();
            left = Condition::Or(Box::new(left), Box::new(self.and()?));
        }
        Ok(left)
    }

    fn and(&mut self) -> Result<Condition, String> {
        let mut left = self.unary()?;
        while self.peek() == Some(&Token::And) {
            self.next();
            left = Condition::And(Box::new(left), Box::new(self.unary()?));
        }
        Ok(left)
    }

    /// What `inner` reads, one level deeper.
    fn deeper(
        &mut self,
        inner: fn(&mut Parser) -> Result<Condition, String>,
    ) -> Result<Condition, String> {
        self.nested += 1;
        if self.nested > MOST_NESTED {
            return Err(format!(
                "more than {MOST_NESTED} `!` and parentheses one in another"
            ));
        }
        let read = inner(self);
        self.nested -= 1;
        read
    }

    fn unary(&mut self) -> Result<Condition, String> {
        if self.peek() == Some(&Token::Not) {
            self.next();
            return Ok(Condition::Not(Box::new(self.deeper(Parser::unary)?)));
        }
        self.primary()
    }

    fn operand(token: Token) -> Result<Operand, String> {
        match token {
            Token::Text(t) => Ok(Operand::Text(t)),
            Token::Ident(name) => Variable::parse(&name)
                .map(Operand::Variable)
                .ok_or_else(|| {
                    let known = "use branch, tag, event, language, parameters.NAME or outputs.NAME";
                    match name.split_once(".outputs.") {
                        Some((_, given)) if name.starts_with("needs.") => {
                            format!("unknown variable `{name}`: it is `outputs.{given}`")
                        }
                        _ => format!("unknown variable `{name}`: {known}"),
                    }
                }),
            other => Err(format!("expected a variable or a text, found `{other}`")),
        }
    }

    fn primary(&mut self) -> Result<Condition, String> {
        match self.next() {
            Some(Token::Open) => {
                let inner = self.deeper(Parser::or)?;
                match self.next() {
                    Some(Token::Close) => Ok(inner),
                    _ => Err("a parenthesis is never closed".to_owned()),
                }
            }
            Some(Token::Ident(word)) if word == "true" || word == "false" => {
                Ok(Condition::Bool(word == "true"))
            }
            Some(first) => {
                let left = Self::operand(first)?;
                match self.peek() {
                    Some(Token::Eq | Token::Ne) => {
                        let equal = self.next() == Some(Token::Eq);
                        let right = Self::operand(
                            self.next()
                                .ok_or("a comparison is missing its right side")?,
                        )?;
                        let (left, right) = language(left, right)?;
                        Ok(if equal {
                            Condition::Equal(left, right)
                        } else {
                            Condition::NotEqual(left, right)
                        })
                    }
                    _ => match left {
                        Operand::Variable(Variable::Language) => {
                            Err("`language` is compared: language == \"rust\"".to_owned())
                        }
                        Operand::Variable(v) => Ok(Condition::Set(v)),
                        Operand::Text(t) => Err(format!(
                            "\"{t}\" alone is not a condition: compare it, e.g. branch == \"{t}\""
                        )),
                    },
                }
            }
            None => Err("the condition ends too early".to_owned()),
        }
    }
}

/// The sides of a comparison, `language` first: it is compared with the name of one.
fn language(left: Operand, right: Operand) -> Result<(Operand, Operand), String> {
    const IT: Operand = Operand::Variable(Variable::Language);
    let (left, right) = if right == IT {
        (right, left)
    } else {
        (left, right)
    };
    match (&left, &right) {
        (left, Operand::Text(name)) if *left == IT => crate::languages::check(name)?,
        (left, _) if *left == IT => {
            return Err("`language` is compared with a name: language == \"rust\"".to_owned());
        }
        _ => {}
    }
    Ok((left, right))
}

/// Reads a condition.
pub fn parse(text: &str) -> Result<Condition, String> {
    let tokens = tokens(text)?;
    if tokens.is_empty() {
        return Err("the condition is empty".to_owned());
    }
    if tokens.len() > MOST_TOKENS {
        return Err(format!(
            "it has more than {MOST_TOKENS} words and operators"
        ));
    }
    let mut parser = Parser {
        tokens,
        at: 0,
        nested: 0,
    };
    let condition = parser.or()?;
    match parser.next() {
        None => Ok(condition),
        Some(extra) => Err(format!("unexpected `{extra}` after the condition")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(branch: &str, event: &str) -> Context {
        Context {
            branch: Some(branch.into()),
            event: Some(event.into()),
            ..Context::default()
        }
    }

    #[test]
    fn what_the_project_is_written_in() {
        let of = |languages: Option<&[&str]>| Context {
            languages: languages.map(|l| l.iter().map(|l| (*l).to_owned()).collect()),
            ..on("main", "push")
        };
        let both = of(Some(&["rust", "node"]));
        assert!(holds("language == 'rust'", &both));
        assert!(holds("'node' == language && branch == 'main'", &both));
        assert!(!holds("language == 'swift'", &both));
        assert!(holds("language != 'swift'", &both));
        assert!(!holds("language != 'node'", &both));
        assert!(!holds("language == 'rust'", &of(Some(&[]))));
        // Nobody could look: it runs, whatever it asks.
        assert!(holds("language == 'rust'", &of(None)));
        assert!(holds("language != 'rust'", &of(None)));
        assert!(holds(
            "!(language == 'rust') && branch == 'main'",
            &of(None)
        ));
        assert!(!holds("language == 'rust' && branch == 'dev'", &of(None)));
        for (wrong, says) in [
            ("language", "is compared"),
            ("!language", "is compared"),
            ("language == branch", "with a name"),
            ("language == 'rustt'", "unknown language `rustt`"),
        ] {
            let e = parse(wrong).unwrap_err();
            assert!(e.contains(says), "{wrong}: {e}");
        }
    }

    fn holds(text: &str, context: &Context) -> bool {
        let read = parse(text).unwrap();
        read.eval(context, &IndexMap::new()).unwrap()
    }

    #[test]
    fn what_a_job_before_gives_is_known_once_it_ended() {
        let parameters = IndexMap::from([("fast".to_owned(), "false".to_owned())]);
        let main = on("main", "push");
        let before = |text: &str| parse(text).unwrap().eval(&main, &parameters);
        for (text, known) in [
            ("outputs.DEPLOY", None),
            ("!outputs.DEPLOY", None),
            ("outputs.DEPLOY == 'yes'", None),
            ("branch == 'main' && outputs.DEPLOY != 'no'", None),
            ("outputs.DEPLOY || parameters.fast", None),
            // One side decides alone.
            ("branch == 'dev' && outputs.DEPLOY", Some(false)),
            ("outputs.DEPLOY && parameters.fast", Some(false)),
            ("outputs.DEPLOY || branch == 'main'", Some(true)),
        ] {
            assert_eq!(before(text), known, "{text}");
        }
        let then = |text: &str, value: Option<&str>| {
            let outputs = value.map(|v| ("DEPLOY", v)).into_iter().collect();
            let read = parse(text).unwrap();
            assert_eq!(read.outputs(), ["DEPLOY"]);
            read.eval_with(&main, &parameters, &outputs)
        };
        let yes = "branch == 'main' && outputs.DEPLOY == 'yes'";
        assert!(then(yes, Some("yes")));
        assert!(!then(yes, Some("no")) && !then(yes, None));
        assert!(then("outputs.DEPLOY != 'no'", None));
        assert!(then("outputs.DEPLOY", Some("0")));
        for nothing in [None, Some(""), Some("false")] {
            assert!(!then("outputs.DEPLOY", nothing));
            assert!(then("!outputs.DEPLOY", nothing));
        }
    }

    #[test]
    fn evaluates_comparisons_and_operators() {
        let main = r#"branch == "main""#;
        assert!(holds(main, &on("main", "push")));
        assert!(!holds(main, &on("dev", "push")));
        let c = r#"branch == 'main' && !(event == "pull_request") || tag"#;
        assert!(holds(c, &on("main", "push")));
        assert!(!holds(c, &on("main", "pull_request")));
        let tagged = Context {
            tag: Some("v1.0.0".into()),
            ..Context::default()
        };
        assert!(holds(c, &tagged));
        assert!(holds("true", &Context::default()));
        assert!(holds(r#"branch != "main""#, &on("dev", "push")));
    }

    #[test]
    fn takes_no_more_of_the_stack_than_a_thread_has() {
        let nots = |n: usize| format!("{}true", "!".repeat(n));
        let parentheses = |n: usize| format!("{}true{}", "(".repeat(n), ")".repeat(n));
        assert!(holds(&nots(MOST_NESTED), &Context::default()));
        assert!(parse(&parentheses(MOST_NESTED)).is_ok());
        for deep in [
            nots(MOST_NESTED + 1),
            nots(200_000),
            parentheses(MOST_NESTED + 1),
        ] {
            assert!(parse(&deep).unwrap_err().contains("more than"));
        }
        // Side by side, they are not one in another.
        assert!(parse(&vec!["!(true)"; 200].join(" || ")).is_ok());
        let words = |n: usize| vec!["true"; n].join(" && ");
        assert!(holds(&words(MOST_TOKENS / 2), &Context::default()));
        assert!(parse(&words(100_000)).unwrap_err().contains("more than"));
    }

    #[test]
    fn explains_what_is_wrong() {
        assert!(parse("").unwrap_err().contains("empty"));
        assert!(
            parse("brnch == \"main\"")
                .unwrap_err()
                .contains("unknown variable `brnch`")
        );
        assert!(
            parse("needs.build.outputs.VERSION == '1'")
                .unwrap_err()
                .ends_with("it is `outputs.VERSION`")
        );
        assert!(
            parse("branch = \"main\"")
                .unwrap_err()
                .contains("unexpected `=`")
        );
        assert!(
            parse("\"main\"")
                .unwrap_err()
                .contains("alone is not a condition")
        );
        assert!(
            parse("branch == \"main")
                .unwrap_err()
                .contains("never closed")
        );
        assert!(
            parse("(branch == \"main\"")
                .unwrap_err()
                .contains("never closed")
        );
        assert!(parse("branch ==").unwrap_err().contains("right side"));
        assert!(
            parse("branch tag")
                .unwrap_err()
                .contains("unexpected `tag`")
        );
    }
}
