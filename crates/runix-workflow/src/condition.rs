//! Conditions of jobs (`if:`): comparisons of `branch`, `tag`, `event` and `parameters.NAME` with text,
//! combined with `&&`, `||`, `!` and parentheses. A condition is checked when the
//! workflow is read, so a typo never waits for a pipeline to fail.

use std::fmt;

use indexmap::IndexMap;

/// What a condition can test.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Variable {
    Branch,
    Tag,
    Event,
    /// `parameters.NAME`.
    Parameter(String),
}

impl Variable {
    fn parse(name: &str) -> Option<Variable> {
        match name {
            "branch" => Some(Variable::Branch),
            "tag" => Some(Variable::Tag),
            "event" => Some(Variable::Event),
            _ => name
                .strip_prefix(crate::parameters::PREFIX)
                .map(|name| Variable::Parameter(name.to_owned())),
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
}

impl Context {
    pub fn is_empty(&self) -> bool {
        *self == Context::default()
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

/// What a condition is read in: what the pipeline was started for, and its parameters.
struct Values<'a> {
    context: &'a Context,
    parameters: &'a IndexMap<String, String>,
}

impl Values<'_> {
    fn get(&self, variable: &Variable) -> Option<&str> {
        match variable {
            Variable::Parameter(name) => self.parameters.get(name).map(String::as_str),
            Variable::Branch => self.context.branch.as_deref(),
            Variable::Tag => self.context.tag.as_deref(),
            Variable::Event => self.context.event.as_deref(),
        }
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
    /// True when the variable has a value; a parameter, neither empty nor `false`.
    Set(Variable),
    Equal(Operand, Operand),
    NotEqual(Operand, Operand),
    Not(Box<Condition>),
    And(Box<Condition>, Box<Condition>),
    Or(Box<Condition>, Box<Condition>),
}

impl Condition {
    pub fn eval(&self, context: &Context, parameters: &IndexMap<String, String>) -> bool {
        self.holds(&Values {
            context,
            parameters,
        })
    }

    /// The parameters it tests.
    pub fn parameters(&self) -> Vec<&str> {
        fn of(operand: &Operand) -> Option<&str> {
            match operand {
                Operand::Variable(v) => name(v),
                Operand::Text(_) => None,
            }
        }
        fn name(variable: &Variable) -> Option<&str> {
            match variable {
                Variable::Parameter(name) => Some(name),
                _ => None,
            }
        }
        match self {
            Condition::Bool(_) => Vec::new(),
            Condition::Set(v) => name(v).into_iter().collect(),
            Condition::Equal(a, b) | Condition::NotEqual(a, b) => {
                [of(a), of(b)].into_iter().flatten().collect()
            }
            Condition::Not(c) => c.parameters(),
            Condition::And(a, b) | Condition::Or(a, b) => [a.parameters(), b.parameters()].concat(),
        }
    }

    fn holds(&self, values: &Values<'_>) -> bool {
        fn value<'a>(values: &'a Values<'_>, operand: &'a Operand) -> Option<&'a str> {
            match operand {
                Operand::Variable(v) => values.get(v),
                Operand::Text(t) => Some(t),
            }
        }
        match self {
            Condition::Bool(b) => *b,
            Condition::Set(v @ Variable::Parameter(_)) => {
                values.get(v).is_some_and(|v| !matches!(v, "" | "false"))
            }
            Condition::Set(v) => values.get(v).is_some(),
            Condition::Equal(a, b) => value(values, a) == value(values, b),
            Condition::NotEqual(a, b) => value(values, a) != value(values, b),
            Condition::Not(c) => !c.holds(values),
            Condition::And(a, b) => a.holds(values) && b.holds(values),
            Condition::Or(a, b) => a.holds(values) || b.holds(values),
        }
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
                    format!("unknown variable `{name}`: use branch, tag, event or parameters.NAME")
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
                        Ok(if equal {
                            Condition::Equal(left, right)
                        } else {
                            Condition::NotEqual(left, right)
                        })
                    }
                    _ => match left {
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
            tag: None,
            event: Some(event.into()),
        }
    }

    #[test]
    fn evaluates_comparisons_and_operators() {
        let main = parse(r#"branch == "main""#).unwrap();
        assert!(main.eval(&on("main", "push"), &IndexMap::new()));
        assert!(!main.eval(&on("dev", "push"), &IndexMap::new()));
        let c = parse(r#"branch == 'main' && !(event == "pull_request") || tag"#).unwrap();
        assert!(c.eval(&on("main", "push"), &IndexMap::new()));
        assert!(!c.eval(&on("main", "pull_request"), &IndexMap::new()));
        let tagged = Context {
            tag: Some("v1.0.0".into()),
            ..Context::default()
        };
        assert!(c.eval(&tagged, &IndexMap::new()));
        assert!(
            parse("true")
                .unwrap()
                .eval(&Context::default(), &IndexMap::new())
        );
        assert!(
            parse(r#"branch != "main""#)
                .unwrap()
                .eval(&on("dev", "push"), &IndexMap::new())
        );
    }

    #[test]
    fn takes_no_more_of_the_stack_than_a_thread_has() {
        let nots = |n: usize| format!("{}true", "!".repeat(n));
        let parentheses = |n: usize| format!("{}true{}", "(".repeat(n), ")".repeat(n));
        assert!(
            parse(&nots(MOST_NESTED))
                .unwrap()
                .eval(&Context::default(), &IndexMap::new())
        );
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
        assert!(
            parse(&words(MOST_TOKENS / 2))
                .unwrap()
                .eval(&Context::default(), &IndexMap::new())
        );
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
