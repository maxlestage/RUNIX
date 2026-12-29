//! Terraform and OpenTofu: the resources of a project whose settings, as they are written,
//! open a network, a storage or a database to everyone, give every right, leave data in
//! clear, or hold a secret. What a variable, another resource or a function gives is not
//! known here, and nothing is said of it.

use std::collections::BTreeMap;
use std::str::FromStr;

use hcl_edit::Span;
use hcl_edit::expr::{Expression, ObjectKey, TraversalOperator};
use hcl_edit::structure::{Body, Structure};
use hcl_edit::template::{Element, Template};
use regex::Regex;
use serde_json::Value;

use crate::iac::{Finding, secret_name};
use crate::vulns::Severity;

/// A block: its attributes, each at its line, and its blocks.
#[derive(Default)]
struct Node {
    line: usize,
    attributes: BTreeMap<String, (usize, Value)>,
    blocks: Vec<(String, Vec<String>, Node)>,
}

impl Node {
    fn get(&self, key: &str) -> Option<&Value> {
        self.attributes.get(key).map(|(_, v)| v)
    }

    fn line(&self, key: &str) -> usize {
        self.attributes
            .get(key)
            .map_or(self.line, |(line, _)| *line)
    }

    fn text(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::as_str)
    }

    fn is(&self, key: &str, value: bool) -> bool {
        // `"true"` is taken for a boolean.
        match self.get(key) {
            Some(Value::Bool(b)) => *b == value,
            Some(Value::String(s)) => s == if value { "true" } else { "false" },
            _ => false,
        }
    }

    /// The texts of a list, or the only one.
    fn texts(&self, key: &str) -> Vec<&str> {
        self.get(key).map(texts).unwrap_or_default()
    }

    /// Its blocks of this kind, those written as a list of objects included.
    fn nodes(&self, kind: &str) -> Vec<Node> {
        let mut nodes: Vec<Node> = (self.blocks.iter())
            .filter(|(k, _, _)| k == kind)
            .map(|(_, _, node)| node.copy())
            .collect();
        if let Some((line, value)) = self.attributes.get(kind) {
            // In JSON, one alone is not in a list.
            let list = match value {
                Value::Array(list) => list.as_slice(),
                one => std::slice::from_ref(one),
            };
            let objects = list.iter().filter_map(Value::as_object);
            nodes.extend(objects.map(|object| {
                Node {
                    line: *line,
                    attributes: (object.iter())
                        .map(|(k, v)| (k.clone(), (*line, v.clone())))
                        .collect(),
                    blocks: Vec::new(),
                }
            }));
        }
        nodes
    }

    fn copy(&self) -> Node {
        Node {
            line: self.line,
            attributes: self.attributes.clone(),
            blocks: (self.blocks.iter())
                .map(|(k, l, n)| (k.clone(), l.clone(), n.copy()))
                .collect(),
        }
    }

    /// Every attribute, its own and those of its blocks.
    fn every(&self, each: &mut dyn FnMut(&str, usize, &Value)) {
        for (key, (line, value)) in &self.attributes {
            each(key, *line, value);
        }
        for (_, _, node) in &self.blocks {
            node.every(each);
        }
    }
}

fn texts(value: &Value) -> Vec<&str> {
    match value {
        Value::Array(list) => list.iter().filter_map(Value::as_str).collect(),
        other => other.as_str().into_iter().collect(),
    }
}

/// What stands for an unknown part of a text.
const UNKNOWN: &str = "${}";

/// What the variables (`var.port`) and the locals (`local.port`) of a module are, when
/// nothing else is said: their defaults, and the values its `terraform.tfvars` gives.
#[derive(Clone, Debug, Default)]
pub struct Scope(BTreeMap<String, Value>);

impl Scope {
    /// That of the files of a folder, by their names.
    pub fn of<'a>(files: impl Iterator<Item = (&'a str, &'a str)>) -> Scope {
        let (mut scope, mut given) = (BTreeMap::new(), Vec::new());
        for (name, text) in files {
            let Ok(body) = Body::from_str(text) else {
                continue;
            };
            if name.ends_with(".tfvars") {
                // The others are only taken when asked for.
                if name == "terraform.tfvars" || name.ends_with(".auto.tfvars") {
                    given.push((name.ends_with(".auto.tfvars"), name, body));
                }
                continue;
            }
            for block in body.blocks() {
                let none = Scope::default();
                match (block.ident.as_str(), block.labels.first()) {
                    ("variable", Some(name)) => {
                        if let Some(a) = block.body.get_attribute("default") {
                            scope.insert(format!("var.{}", name.as_str()), value(&a.value, &none));
                        }
                    }
                    ("locals", _) => {
                        let all = block.body.attributes();
                        scope.extend(all.map(|a| {
                            (format!("local.{}", a.key.as_str()), value(&a.value, &none))
                        }));
                    }
                    _ => {}
                }
            }
        }
        // In the order Terraform reads them: the last one wins.
        given.sort_by_key(|(auto, name, _)| (*auto, *name));
        for (_, _, body) in &given {
            for a in body.attributes() {
                let value = value(&a.value, &Scope::default());
                scope.insert(format!("var.{}", a.key.as_str()), value);
            }
        }
        Scope(scope)
    }

    /// What `var.port` is, or `local.port`.
    fn get(&self, expression: &Expression) -> Value {
        let known = || {
            let traversal = expression.as_traversal()?;
            let of = traversal.expr.as_variable()?.as_str();
            let [operator] = traversal.operators.as_slice() else {
                return None;
            };
            let TraversalOperator::GetAttr(name) = operator.value() else {
                return None;
            };
            self.0.get(&format!("{of}.{}", name.as_str())).cloned()
        };
        known().unwrap_or_default()
    }
}

fn template(template: &Template, scope: &Scope) -> String {
    let part = |element: &Element| match element {
        Element::Literal(text) => text.as_str().to_owned(),
        Element::Interpolation(i) => match value(&i.expr, scope) {
            Value::String(text) => text,
            Value::Null | Value::Array(_) | Value::Object(_) => UNKNOWN.to_owned(),
            other => other.to_string(),
        },
        Element::Directive(_) => UNKNOWN.to_owned(),
    };
    template.iter().map(part).collect()
}

/// A value as it is written, with what `scope` knows: `null` when it is only known once
/// applied.
fn value(expression: &Expression, scope: &Scope) -> Value {
    match expression {
        Expression::Bool(b) => Value::Bool(**b),
        Expression::Number(n) => {
            let number = n.as_i64().map(Value::from);
            number
                .or_else(|| n.as_f64().map(Value::from))
                .unwrap_or_default()
        }
        Expression::String(s) => Value::String(s.as_str().to_owned()),
        Expression::StringTemplate(t) => Value::String(template(t, scope)),
        Expression::HeredocTemplate(t) => Value::String(template(&t.template, scope)),
        Expression::Parenthesis(p) => value(p.inner(), scope),
        Expression::Traversal(_) => scope.get(expression),
        Expression::Array(list) => list.iter().map(|e| value(e, scope)).collect(),
        Expression::Object(object) => (object.iter())
            .filter_map(|(key, v)| {
                let key = match key {
                    ObjectKey::Ident(ident) => ident.as_str().to_owned(),
                    ObjectKey::Expression(Expression::Variable(name)) => name.as_str().to_owned(),
                    ObjectKey::Expression(e) => value(e, scope).as_str()?.to_owned(),
                };
                Some((key, value(v.expr(), scope)))
            })
            .collect(),
        // `jsonencode({…})` is the policy itself; `toset([…])` its list.
        Expression::FuncCall(call)
            if [
                "jsonencode",
                "toset",
                "tolist",
                "tostring",
                "tonumber",
                "sensitive",
                "nonsensitive",
            ]
            .contains(&call.name.name.as_str()) =>
        {
            let first = call.args.iter().next();
            first.map(|e| value(e, scope)).unwrap_or_default()
        }
        _ => Value::Null,
    }
}

fn node(
    body: &Body,
    line: usize,
    at: &dyn Fn(Option<std::ops::Range<usize>>) -> usize,
    scope: &Scope,
) -> Node {
    let mut node_ = Node {
        line,
        ..Node::default()
    };
    for structure in body {
        match structure {
            Structure::Attribute(a) => {
                // One set to `null` is as if it was not there.
                if !matches!(a.value, Expression::Null(_)) {
                    let line = at(a.span());
                    let key = a.key.as_str().to_owned();
                    node_.attributes.insert(key, (line, value(&a.value, scope)));
                }
            }
            Structure::Block(b) => {
                let line = at(b.span());
                let labels: Vec<String> = b.labels.iter().map(|l| l.as_str().to_owned()).collect();
                let kind = b.ident.as_str();
                // `dynamic "ingress" { content { … } }` makes blocks `ingress`.
                match (kind, labels.first()) {
                    ("dynamic", Some(made)) => {
                        for content in b.body.get_blocks("content") {
                            let line = at(content.span());
                            let content = node(&content.body, line, at, scope);
                            node_.blocks.push((made.clone(), Vec::new(), content));
                        }
                    }
                    _ => {
                        let inside = node(&b.body, line, at, scope);
                        node_.blocks.push((kind.to_owned(), labels, inside));
                    }
                }
            }
        }
    }
    node_
}

/// The rules a file ignores, in a comment of any of its kinds.
fn allowed(text: &str) -> Vec<String> {
    let mut rules = crate::iac::allowed(text);
    for (_, after) in text.lines().filter_map(|l| l.split_once("//")) {
        if let Some((_, names)) = after.split_once("runix:allow") {
            rules.extend(names.split([' ', ',']).map(|r| r.trim().to_owned()));
        }
    }
    rules
}

/// Ports nobody opens to everyone: what administers a machine, and what holds data.
const GUARDED: [(i64, &str); 24] = [
    (22, "SSH"),
    (23, "Telnet"),
    (135, "RPC"),
    (139, "NetBIOS"),
    (445, "SMB"),
    (1433, "SQL Server"),
    (1521, "Oracle"),
    (2375, "Docker"),
    (2376, "Docker"),
    (2379, "etcd"),
    (3306, "MySQL"),
    (3389, "RDP"),
    (5432, "PostgreSQL"),
    (5672, "RabbitMQ"),
    (5900, "VNC"),
    (5984, "CouchDB"),
    (5985, "WinRM"),
    (5986, "WinRM"),
    (6379, "Redis"),
    (9042, "Cassandra"),
    (9200, "Elasticsearch"),
    (10250, "kubelet"),
    (11211, "Memcached"),
    (27017, "MongoDB"),
];

/// What a range of ports opens that it should not.
fn opens(from: i64, to: i64) -> Option<String> {
    if from <= 1 && to >= 65535 {
        return Some("every port".to_owned());
    }
    let mut names: Vec<String> = (GUARDED.iter())
        .filter(|(port, _)| (from..=to).contains(port))
        .map(|(port, name)| format!("{name} ({port})"))
        .collect();
    let more = names.len().saturating_sub(3);
    names.truncate(3);
    if more > 0 {
        names.push(format!("{more} more"));
    }
    (!names.is_empty()).then(|| names.join(", "))
}

/// `22`, `"22"`, `"1000-2000"`, `"*"`.
fn range(value: &Value) -> Option<(i64, i64)> {
    if let Some(port) = value.as_i64() {
        return Some((port, port));
    }
    let text = value.as_str()?.trim();
    if text == "*" {
        return Some((0, 65535));
    }
    let (from, to) = text.split_once('-').unwrap_or((text, text));
    Some((from.trim().parse().ok()?, to.trim().parse().ok()?))
}

/// An address that is every one.
fn everyone(address: &str) -> bool {
    let all = ["0.0.0.0/0", "::/0", "0::/0", "*", "internet", "any"];
    all.contains(&address.trim().to_ascii_lowercase().as_str())
}

/// Whether a protocol goes over TCP: SSH and the databases do.
fn over_tcp(protocol: Option<&Value>) -> bool {
    match protocol {
        None | Some(Value::Null) => true,
        Some(p) => {
            let name = p.as_str().map(str::to_ascii_lowercase);
            let name = name.unwrap_or_else(|| p.to_string());
            ["tcp", "6", "-1", "all", "*"].contains(&name.as_str())
        }
    }
}

/// What one inbound rule of AWS opens to everyone.
fn aws_opens(rule: &Node, protocol: &str, sources: &[&str]) -> Option<(usize, String)> {
    let key = (sources.iter()).find(|key| rule.texts(key).into_iter().any(everyone))?;
    let protocol = rule.get(protocol);
    if !over_tcp(protocol) {
        return None;
    }
    let every = protocol.is_some_and(|p| {
        p.as_i64() == Some(-1) || p.as_str().is_some_and(|p| p == "-1" || p == "all")
    });
    let port = |key: &str| rule.get(key).and_then(range).map(|r| r.0);
    let (from, to) = if every {
        (0, 65535)
    } else {
        (port("from_port")?, port("to_port")?)
    };
    Some((rule.line(key), opens(from, to)?))
}

/// Whether a policy lets anyone do anything (`"Action": "*"` on `"Resource": "*"`), or
/// anyone at all do something, unconditionally.
fn policy(document: &Value) -> (bool, bool) {
    let parsed;
    let document = match document {
        Value::String(text) => {
            parsed = serde_json::from_str(text).unwrap_or_default();
            &parsed
        }
        other => other,
    };
    let statements = match document.get("Statement") {
        Some(Value::Array(list)) => list.iter().collect(),
        Some(one) => vec![one],
        None => Vec::new(),
    };
    let star = |v: Option<&Value>| v.is_some_and(|v| texts(v).contains(&"*"));
    let (mut every, mut anyone) = (false, false);
    for s in statements {
        if s.get("Effect").and_then(Value::as_str) != Some("Allow") {
            continue;
        }
        every |= star(s.get("Action")) && star(s.get("Resource"));
        let who = s.get("Principal");
        anyone |=
            (star(who) || star(who.and_then(|w| w.get("AWS")))) && s.get("Condition").is_none();
    }
    (every, anyone)
}

/// The name of a setting whose text is a secret itself: `master_password`, not
/// `password_length`, `http_tokens` or `secret_name`.
fn holds_secret(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let ends = [
        "password",
        "passwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "private_key",
        "access_key",
        "secret_key",
        "secret_string",
        "secret_value",
    ];
    secret_name(&name) && ends.iter().any(|end| name.ends_with(end))
}

/// The secrets written in a value: the names they have.
fn secrets(name: &str, value: &Value, found: &mut Vec<String>) {
    match value {
        Value::String(text)
            if holds_secret(name) && !text.trim().is_empty() && !text.contains(UNKNOWN) =>
        {
            found.push(name.to_owned());
        }
        Value::Array(list) => list.iter().for_each(|v| secrets(name, v, found)),
        Value::Object(object) => {
            // `{ name = "DB_PASSWORD", value = "…" }`, as the containers of AWS and Azure.
            let named = object.get("name").and_then(Value::as_str);
            if let (Some(named), Some(value)) = (named, object.get("value")) {
                secrets(named, value, found);
            }
            for (key, value) in object {
                secrets(key, value, found);
            }
        }
        _ => {}
    }
}

/// Whether the texts in a value have what is looked for.
fn holds(value: &Value, what: &Regex) -> bool {
    match value {
        Value::String(text) => what.is_match(text),
        Value::Array(list) => list.iter().any(|v| holds(v, what)),
        Value::Object(object) => object.values().any(|v| holds(v, what)),
        _ => false,
    }
}

/// Is this file one of theirs: `main.tf`, `main.tofu`, `prod.tfvars`?
pub(crate) fn is_terraform(name: &str) -> bool {
    let name = name.strip_suffix(".json").unwrap_or(name);
    [".tf", ".tofu", ".tfvars"]
        .iter()
        .any(|e| name.ends_with(e))
}

/// A `*.tf.json`, or a `*.tfvars.json`, in the syntax of the others, of which JSON is only
/// another writing; with the line of the file that each of its lines is from.
pub(crate) fn of_json(name: &str, text: &str) -> (String, Vec<usize>) {
    let Ok(Value::Object(all)) = serde_json::from_str::<Value>(text) else {
        // Not of JSON: said as any other that cannot be read.
        return ("not JSON {".to_owned(), vec![1]);
    };
    let mut out = Lines {
        text: String::new(),
        lines: Vec::new(),
        from: text,
    };
    if name.ends_with(".tfvars.json") {
        out.attributes(&all, 0);
        return (out.text, out.lines);
    }
    let blocks = |value: &Value| -> Vec<Value> {
        match value {
            Value::Array(list) => list.clone(),
            one => vec![one.clone()],
        }
    };
    for (kind, value) in &all {
        let at = out.find(kind, 0);
        // How many names it has: `resource "TYPE" "NAME"`.
        let labels = match kind.as_str() {
            "resource" | "data" | "ephemeral" => 2,
            "variable" | "output" | "module" | "provider" | "check" => 1,
            "//" => {
                out.comment(value, at);
                continue;
            }
            _ => 0,
        };
        let mut found: Vec<(Vec<String>, usize, Value)> = (blocks(value).into_iter())
            .map(|value| (Vec::new(), at, value))
            .collect();
        for _ in 0..labels {
            found = (found.into_iter())
                .flat_map(|(names, at, value)| {
                    let object = value.as_object().cloned().unwrap_or_default();
                    let inner: Vec<_> = (object.into_iter())
                        .filter(|(name, _)| name != "//")
                        .flat_map(|(name, value)| {
                            let at = out.find(&name, at);
                            let names: Vec<String> = names.iter().cloned().chain([name]).collect();
                            (blocks(&value).into_iter()).map(move |v| (names.clone(), at, v))
                        })
                        .collect();
                    inner
                })
                .collect();
        }
        for (names, at, value) in found {
            let names: String = names
                .iter()
                .map(|n| format!(" {}", Value::from(&**n)))
                .collect();
            out.line(&format!("{kind}{names} {{"), at);
            if let Value::Object(body) = &value {
                out.attributes(body, at);
            }
            out.line("}", at);
        }
    }
    (out.text, out.lines)
}

/// What is written of a file in JSON, line by line.
struct Lines<'a> {
    text: String,
    lines: Vec<usize>,
    from: &'a str,
}

impl Lines<'_> {
    /// Where a name is, in bytes, from there on.
    fn find(&self, name: &str, from: usize) -> usize {
        let quoted = Value::from(name).to_string();
        self.from[from..].find(&quoted).map_or(from, |at| from + at)
    }

    fn line(&mut self, text: &str, at: usize) {
        self.text.push_str(text);
        self.text.push('\n');
        self.lines.push(self.from[..at].matches('\n').count() + 1);
    }

    fn comment(&mut self, value: &Value, at: usize) {
        for line in value.as_str().unwrap_or_default().lines() {
            self.line(&format!("# {line}"), at);
        }
    }

    fn attributes(&mut self, body: &serde_json::Map<String, Value>, from: usize) {
        for (key, value) in body {
            let at = self.find(key, from);
            if key == "//" {
                self.comment(value, at);
            } else if key
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
            {
                self.line(&format!("{key} = {value}"), at);
            }
        }
    }
}

/// `terraform.tfstate`, and what is kept of it.
pub(crate) fn is_state(name: &str) -> bool {
    name.ends_with(".tfstate") || name.ends_with(".tfstate.backup")
}

/// What is said of a state among the files of a project.
pub(crate) fn state_finding(file: &str) -> Finding {
    Finding {
        rule: "terraform-state",
        severity: Severity::High,
        file: file.to_owned(),
        line: 1,
        place: "state".into(),
        message: "the state of the infrastructure among the files of the project, with every secret of its resources in clear: keep it in a backend, and out of Git".into(),
    }
}

/// What is wrong in a file of Terraform, by itself.
pub fn findings(file: &str, text: &str) -> Vec<Finding> {
    findings_in(file, text, &Scope::default())
}

/// What is wrong in a file of a module, whose variables are known.
pub fn findings_in(file: &str, text: &str, scope: &Scope) -> Vec<Finding> {
    let allow = allowed(text);
    let mut found = Vec::new();
    let mut say = |rule: &'static str, severity, line, place: &str, message: String| {
        if !allow.iter().any(|a| a == rule) {
            found.push(Finding {
                rule,
                severity,
                file: file.to_owned(),
                line,
                place: place.to_owned(),
                message,
            });
        }
    };
    let body = match Body::from_str(text) {
        Ok(body) => body,
        Err(e) => {
            let line = e.location().line();
            say(
                "terraform-unread",
                Severity::Medium,
                line,
                "file",
                format!("not checked: {}", e.message()),
            );
            return found;
        }
    };
    let starts: Vec<usize> = text.match_indices('\n').map(|(at, _)| at).collect();
    let at = |span: Option<std::ops::Range<usize>>| {
        span.map_or(1, |s| starts.partition_point(|n| *n < s.start) + 1)
    };
    // As it is written, for the secrets: one that comes from a variable is told there.
    let root = node(&body, 1, &at, &Scope::default());
    if file.ends_with(".tfvars") {
        for (name, (line, value)) in &root.attributes {
            let mut names = Vec::new();
            secrets(name, value, &mut names);
            for name in names {
                say(
                    "terraform-secret",
                    Severity::High,
                    *line,
                    "values",
                    secret_said(&name),
                );
            }
        }
        return found;
    }
    let piped = Regex::new(r"\b(curl|wget)\b[^|;&]*\|\s*(sudo\s+)?(ba|z|da|k)?sh\b").unwrap();
    let applied = node(&body, 1, &at, scope);
    for ((kind, labels, block), (_, _, known)) in root.blocks.iter().zip(&applied.blocks) {
        let name = labels.join(".");
        let place = match kind.as_str() {
            "resource" => name,
            _ => format!("{kind} {name}"),
        };
        let place = place.trim();
        match kind.as_str() {
            "variable" => {
                let name = labels.first().map_or("", String::as_str);
                let mut names = Vec::new();
                if let Some(value) = block.get("default") {
                    secrets(name, value, &mut names);
                }
                for name in names {
                    say(
                        "terraform-secret",
                        Severity::High,
                        block.line("default"),
                        place,
                        secret_said(&name),
                    );
                }
                continue;
            }
            "module" => {
                if let Some(why) = unpinned(block) {
                    say(
                        "terraform-module-unpinned",
                        Severity::Medium,
                        block.line("source"),
                        place,
                        why,
                    );
                }
            }
            "resource" | "data" | "provider" => {}
            _ => continue,
        }
        // One that is not made.
        if known.get("count").and_then(Value::as_i64) == Some(0) {
            continue;
        }
        block.every(&mut |key, line, value| {
            let mut names = Vec::new();
            if !["tags", "labels", "tags_all", "default_tags"].contains(&key) {
                secrets(key, value, &mut names);
            }
            for name in names {
                say("terraform-secret", Severity::High, line, place, secret_said(&name));
            }
            if holds(value, &piped) {
                say(
                    "terraform-pipe-shell",
                    Severity::High,
                    line,
                    place,
                    "a script from the network piped to a shell, unchecked: download it, check its checksum, then run it".into(),
                );
            }
        });
        let of = labels.first().map_or("", String::as_str);
        // What is put in a store of secrets is one, whatever its name.
        for key in kept(of, block) {
            let written = |v: &str| !v.trim().is_empty() && !v.contains(UNKNOWN);
            if kind == "resource" && block.text(key).is_some_and(written) {
                say(
                    "terraform-secret",
                    Severity::High,
                    block.line(key),
                    place,
                    secret_said(key),
                );
            }
        }
        if kind == "resource" || kind == "data" {
            resource(of, known, &mut |rule, severity, line, message| {
                say(rule, severity, line, place, message);
            });
        }
    }
    found
}

fn secret_said(name: &str) -> String {
    format!(
        "{name}: a secret written here, for whoever reads the project; give it as a `sensitive` variable, or read it from a store of secrets"
    )
}

/// The settings of a resource that are the secret it keeps.
fn kept(of: &str, block: &Node) -> &'static [&'static str] {
    match of {
        "azurerm_key_vault_secret" => &["value"],
        "aws_ssm_parameter" if block.text("type") == Some("SecureString") => &["value"],
        "google_secret_manager_secret_version" => &["secret_data"],
        "github_actions_secret" | "github_actions_organization_secret" => &["plaintext_value"],
        _ => &[],
    }
}

/// Why a module is not always the same one.
fn unpinned(module: &Node) -> Option<String> {
    let source = module.text("source")?;
    if source.contains(UNKNOWN) || source.starts_with(['.', '/']) {
        return None;
    }
    let git = source.starts_with("git::")
        || source.starts_with("git@")
        || source.starts_with("github.com/")
        || source.starts_with("bitbucket.org/");
    if git {
        return (!source.contains("ref=")).then(|| {
            format!("{source}: whatever is on its default branch, today: give a tag or a commit (`?ref=`)")
        });
    }
    // One of a registry: `terraform-aws-modules/vpc/aws`, `app.example.org/acme/vpc/aws`.
    let registry = !source.contains("::") && !source.contains("://");
    let parts = source.split("//").next().unwrap_or("").split('/').count();
    (registry && (3..=4).contains(&parts) && module.get("version").is_none())
        .then(|| format!("{source}: its last version, whichever it is: give a `version`"))
}

type Say<'a> = dyn FnMut(&'static str, Severity, usize, String) + 'a;

fn resource(of: &str, block: &Node, say: &mut Say<'_>) {
    let open = |what: &str| {
        format!(
            "{what} open to the whole Internet: let in only the addresses that need it, or go through a bastion or a VPN"
        )
    };
    let sources = ["cidr_blocks", "ipv6_cidr_blocks", "cidr_ipv4", "cidr_ipv6"];
    let mut opened: Vec<(usize, String)> = Vec::new();
    match of {
        "aws_security_group" | "aws_default_security_group" => {
            let rules = block.nodes("ingress");
            opened.extend((rules.iter()).filter_map(|rule| aws_opens(rule, "protocol", &sources)));
        }
        "aws_security_group_rule" if block.text("type") == Some("ingress") => {
            opened.extend(aws_opens(block, "protocol", &sources));
        }
        "aws_vpc_security_group_ingress_rule" => {
            opened.extend(aws_opens(block, "ip_protocol", &sources));
        }
        "google_compute_firewall"
            if block.text("direction") != Some("EGRESS") && !block.is("disabled", true) =>
        {
            if block.texts("source_ranges").into_iter().any(everyone) {
                for rule in block.nodes("allow") {
                    if !over_tcp(rule.get("protocol")) {
                        continue;
                    }
                    let line = rule.line;
                    match rule.get("ports") {
                        None => opened.push((line, "every port".into())),
                        Some(Value::Array(ports)) => {
                            let ranges = ports.iter().filter_map(range);
                            opened.extend(ranges.filter_map(|(a, b)| Some((line, opens(a, b)?))));
                        }
                        _ => {}
                    }
                }
            }
        }
        "azurerm_network_security_rule" => opened.extend(azure_opens(block)),
        "azurerm_network_security_group" => {
            let rules = block.nodes("security_rule");
            opened.extend(rules.iter().flat_map(azure_opens));
        }
        _ => {}
    }
    for (line, what) in opened {
        say("terraform-open-port", Severity::High, line, open(&what));
    }

    let public = |who: &str| {
        format!(
            "{who}: everyone may read what it keeps; if it is meant to be a public site, say so with `# runix:allow terraform-public-storage`"
        )
    };
    match of {
        "aws_s3_bucket" | "aws_s3_bucket_acl" => {
            if let Some(acl) = block.text("acl")
                && ["public-read", "public-read-write", "authenticated-read"].contains(&acl)
            {
                let what = public(&format!("acl {acl}"));
                say(
                    "terraform-public-storage",
                    Severity::High,
                    block.line("acl"),
                    what,
                );
            }
        }
        "aws_s3_bucket_public_access_block" => {
            let guards = [
                "block_public_acls",
                "block_public_policy",
                "ignore_public_acls",
                "restrict_public_buckets",
            ];
            if let Some(off) = guards.iter().find(|g| block.is(g, false)) {
                let what = format!("{off} = false: the bucket can be made public");
                say(
                    "terraform-public-storage",
                    Severity::Medium,
                    block.line(off),
                    what,
                );
            }
        }
        "azurerm_storage_container" => {
            if let Some(access) = block.text("container_access_type")
                && ["blob", "container"].contains(&access)
            {
                let what = public(&format!("container_access_type {access}"));
                let line = block.line("container_access_type");
                say("terraform-public-storage", Severity::High, line, what);
            }
        }
        _ => {}
    }

    // Everyone on the Internet, but where it is how a service is made public.
    if of.starts_with("google_") && (of.ends_with("_iam_member") || of.ends_with("_iam_binding")) {
        let role = block.text("role").unwrap_or("");
        for key in ["member", "members"] {
            let anyone = ["allUsers", "allAuthenticatedUsers"];
            let who = block.texts(key).into_iter().find(|m| anyone.contains(m));
            if let Some(who) = who
                && !role.ends_with(".invoker")
            {
                let what = format!("{role} for {who}: anyone on the Internet has it");
                say(
                    "terraform-public-access",
                    Severity::High,
                    block.line(key),
                    what,
                );
            }
        }
    }

    let database = "the database has an address on the Internet: keep it in the private network";
    if block.is("publicly_accessible", true) {
        let line = block.line("publicly_accessible");
        say(
            "terraform-public-database",
            Severity::High,
            line,
            format!("publicly_accessible: {database}"),
        );
    }
    if of == "google_sql_database_instance" {
        let settings = block.nodes("settings");
        let networks = (settings.iter())
            .flat_map(|s| s.nodes("ip_configuration"))
            .flat_map(|c| c.nodes("authorized_networks"));
        for network in networks {
            if network.text("value").is_some_and(everyone) {
                let what = "authorized_networks: anyone on the Internet reaches the database: give the addresses that need it, or a private one";
                say(
                    "terraform-public-database",
                    Severity::High,
                    network.line("value"),
                    what.into(),
                );
            }
        }
    }
    if of.starts_with("azurerm_")
        && of.ends_with("_firewall_rule")
        && block.text("start_ip_address") == Some("0.0.0.0")
        && block.text("end_ip_address") == Some("255.255.255.255")
    {
        let what = "every address of the Internet reaches the database: give those that need it, or a private one";
        say(
            "terraform-public-database",
            Severity::High,
            block.line("start_ip_address"),
            what.into(),
        );
    }

    let every = "every action on every resource: whoever takes this role owns the account; list what it needs";
    match of {
        "aws_iam_policy"
        | "aws_iam_role_policy"
        | "aws_iam_user_policy"
        | "aws_iam_group_policy" => {
            if block.get("policy").is_some_and(|p| policy(p).0) {
                say(
                    "terraform-every-right",
                    Severity::High,
                    block.line("policy"),
                    every.into(),
                );
            }
        }
        "aws_iam_policy_document" => {
            for s in block.nodes("statement") {
                let allows = s.get("effect").is_none() || s.text("effect") == Some("Allow");
                let star = |key: &str| s.texts(key).contains(&"*");
                if allows
                    && star("actions")
                    && star("resources")
                    && s.nodes("principals").is_empty()
                {
                    say(
                        "terraform-every-right",
                        Severity::High,
                        s.line("actions"),
                        every.into(),
                    );
                }
            }
        }
        "aws_s3_bucket_policy"
        | "aws_sqs_queue_policy"
        | "aws_sns_topic_policy"
        | "aws_ecr_repository_policy"
        | "aws_secretsmanager_secret_policy"
            if block.get("policy").is_some_and(|p| policy(p).1) =>
        {
            let what = "Principal \"*\" without a condition: anyone, of any account, may do it";
            say(
                "terraform-public-access",
                Severity::High,
                block.line("policy"),
                what.into(),
            );
        }
        _ => {}
    }

    let clear = "what it keeps is not encrypted";
    for key in [
        "storage_encrypted",
        "encrypted",
        "encrypt_at_rest",
        "at_rest_encryption_enabled",
        "transit_encryption_enabled",
    ] {
        if block.is(key, false) {
            let what = if key.starts_with("transit") {
                "what goes to it is not encrypted"
            } else {
                clear
            };
            say(
                "terraform-unencrypted",
                Severity::Medium,
                block.line(key),
                format!("{key} = false: {what}"),
            );
        }
    }
    let unsaid = match of {
        "aws_db_instance" => {
            let from = [
                "replicate_source_db",
                "snapshot_identifier",
                "restore_to_point_in_time",
            ];
            let set = |key: &&str| block.get(key).is_some() || !block.nodes(key).is_empty();
            (!from.iter().any(set)).then_some("storage_encrypted")
        }
        "aws_efs_file_system" => Some("encrypted"),
        _ => None,
    };
    if let Some(key) = unsaid.filter(|key| block.get(key).is_none()) {
        let what = format!("no {key}: {clear}, as when it is false");
        say("terraform-unencrypted", Severity::Medium, block.line, what);
    }

    for (key, bad, what) in [
        (
            "https_traffic_only_enabled",
            "false",
            "plain HTTP is answered",
        ),
        (
            "enable_https_traffic_only",
            "false",
            "plain HTTP is answered",
        ),
        (
            "min_tls_version",
            "TLS1_0",
            "a broken version of TLS is accepted",
        ),
        (
            "min_tls_version",
            "TLS1_1",
            "a broken version of TLS is accepted",
        ),
        (
            "minimum_protocol_version",
            "TLSv1",
            "a broken version of TLS is accepted",
        ),
        (
            "minimum_protocol_version",
            "TLSv1.1_2016",
            "a broken version of TLS is accepted",
        ),
    ] {
        block.every(&mut |name, line, value| {
            let is = value.as_str() == Some(bad)
                || value.as_bool().is_some_and(|b| b.to_string() == bad);
            if name == key && is {
                say(
                    "terraform-weak-tls",
                    Severity::Medium,
                    line,
                    format!("{key} = {bad}: {what}"),
                );
            }
        });
    }
    for options in block.nodes("metadata_options") {
        if options.text("http_tokens") == Some("optional") {
            let what = "http_tokens = \"optional\": a request made in the name of the machine (SSRF) reads its credentials: require them (IMDSv2)";
            say(
                "terraform-metadata",
                Severity::Medium,
                options.line("http_tokens"),
                what.into(),
            );
        }
    }
}

/// What a rule of Azure opens to everyone.
fn azure_opens(rule: &Node) -> Vec<(usize, String)> {
    let is = |key: &str, what: &str| rule.text(key).is_some_and(|v| v.eq_ignore_ascii_case(what));
    if !is("direction", "Inbound") || !is("access", "Allow") || !over_tcp(rule.get("protocol")) {
        return Vec::new();
    }
    let from = ["source_address_prefix", "source_address_prefixes"];
    let Some(key) = (from.iter()).find(|key| rule.texts(key).into_iter().any(everyone)) else {
        return Vec::new();
    };
    let mut ports: Vec<&Value> = rule.get("destination_port_range").into_iter().collect();
    if let Some(Value::Array(more)) = rule.get("destination_port_ranges") {
        ports.extend(more);
    }
    let ranges = ports.into_iter().filter_map(range);
    ranges
        .filter_map(|(a, b)| Some((rule.line(key), opens(a, b)?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rules found, each with its line.
    fn rules(text: &str) -> Vec<(&'static str, usize)> {
        let found = findings("main.tf", text);
        found.into_iter().map(|f| (f.rule, f.line)).collect()
    }

    #[test]
    fn ports_open_to_everyone_are_told() {
        for (text, line, what) in [
            (
                "resource \"aws_security_group\" \"a\" {\n  ingress {\n    from_port   = 22\n    to_port     = 22\n    protocol    = \"tcp\"\n    cidr_blocks = [\"10.0.0.0/8\", \"0.0.0.0/0\"]\n  }\n}\n",
                6,
                "SSH (22) open",
            ),
            (
                "resource \"aws_security_group\" \"a\" {\n  ingress = [{ from_port = 0, to_port = 0, protocol = \"-1\", ipv6_cidr_blocks = [\"::/0\"] }]\n}\n",
                2,
                "every port open",
            ),
            (
                "resource \"aws_security_group\" \"a\" {\n  dynamic \"ingress\" {\n    for_each = [1]\n    content {\n      from_port = 3000\n      to_port = 6000\n      protocol = \"tcp\"\n      cidr_blocks = [\"0.0.0.0/0\"]\n    }\n  }\n}\n",
                8,
                "MySQL (3306), RDP (3389), PostgreSQL (5432), 5 more open",
            ),
            (
                "resource \"aws_security_group_rule\" \"a\" {\n  type = \"ingress\"\n  from_port = 5432\n  to_port = 5432\n  protocol = \"tcp\"\n  cidr_blocks = [\"0.0.0.0/0\"]\n}\n",
                6,
                "PostgreSQL (5432)",
            ),
            (
                "resource \"aws_vpc_security_group_ingress_rule\" \"a\" {\n  ip_protocol = -1\n  cidr_ipv4 = \"0.0.0.0/0\"\n}\n",
                3,
                "every port",
            ),
            (
                "resource \"google_compute_firewall\" \"a\" {\n  source_ranges = [\"0.0.0.0/0\"]\n  allow {\n    protocol = \"tcp\"\n    ports = [\"80\", \"20-30\"]\n  }\n}\n",
                3,
                "SSH (22), Telnet (23)",
            ),
            (
                "resource \"azurerm_network_security_rule\" \"a\" {\n  direction = \"Inbound\"\n  access = \"Allow\"\n  protocol = \"Tcp\"\n  source_address_prefix = \"Internet\"\n  destination_port_range = \"3389\"\n}\n",
                5,
                "RDP (3389)",
            ),
        ] {
            let found = findings("main.tf", text);
            assert_eq!(found.len(), 1, "{text}\n{found:#?}");
            assert_eq!(
                (found[0].rule, found[0].line),
                ("terraform-open-port", line),
                "{text}"
            );
            assert!(found[0].message.contains(what), "{}", found[0].message);
        }
        // A web site, what goes out, a closed network, what is not known, what is not made.
        for text in [
            "resource \"aws_security_group\" \"a\" {\n  ingress {\n    from_port = 443\n    to_port = 443\n    protocol = \"tcp\"\n    cidr_blocks = [\"0.0.0.0/0\"]\n  }\n  egress {\n    from_port = 0\n    to_port = 0\n    protocol = \"-1\"\n    cidr_blocks = [\"0.0.0.0/0\"]\n  }\n}\n",
            "resource \"aws_security_group_rule\" \"a\" {\n  type = \"ingress\"\n  from_port = 22\n  to_port = 22\n  protocol = \"tcp\"\n  cidr_blocks = var.office\n}\n",
            "resource \"aws_security_group_rule\" \"a\" {\n  type = \"ingress\"\n  from_port = var.port\n  to_port = var.port\n  protocol = \"tcp\"\n  cidr_blocks = [\"0.0.0.0/0\"]\n}\n",
            "resource \"aws_security_group_rule\" \"a\" {\n  count = 0\n  type = \"ingress\"\n  from_port = 22\n  to_port = 22\n  protocol = \"tcp\"\n  cidr_blocks = [\"0.0.0.0/0\"]\n}\n",
            "resource \"google_compute_firewall\" \"a\" {\n  source_ranges = [\"0.0.0.0/0\"]\n  allow {\n    protocol = \"icmp\"\n  }\n}\n",
            "resource \"azurerm_network_security_rule\" \"a\" {\n  direction = \"Inbound\"\n  access = \"Deny\"\n  protocol = \"*\"\n  source_address_prefix = \"*\"\n  destination_port_range = \"*\"\n}\n",
        ] {
            assert_eq!(rules(text), [], "{text}");
        }
    }

    #[test]
    fn storage_databases_and_rights_given_to_everyone_are_told() {
        for (text, rule, line) in [
            (
                "resource \"aws_s3_bucket_acl\" \"a\" {\n  acl = \"public-read\"\n}\n",
                "terraform-public-storage",
                2,
            ),
            (
                "resource \"aws_s3_bucket_public_access_block\" \"a\" {\n  block_public_acls = true\n  block_public_policy = false\n}\n",
                "terraform-public-storage",
                3,
            ),
            (
                "resource \"azurerm_storage_container\" \"a\" {\n  container_access_type = \"blob\"\n}\n",
                "terraform-public-storage",
                2,
            ),
            (
                "resource \"google_storage_bucket_iam_member\" \"a\" {\n  role = \"roles/storage.objectViewer\"\n  member = \"allUsers\"\n}\n",
                "terraform-public-access",
                3,
            ),
            (
                "resource \"aws_db_instance\" \"a\" {\n  storage_encrypted = true\n  publicly_accessible = true\n}\n",
                "terraform-public-database",
                3,
            ),
            (
                "resource \"google_sql_database_instance\" \"a\" {\n  settings {\n    ip_configuration {\n      authorized_networks {\n        value = \"0.0.0.0/0\"\n      }\n    }\n  }\n}\n",
                "terraform-public-database",
                5,
            ),
            (
                "resource \"azurerm_mssql_firewall_rule\" \"a\" {\n  start_ip_address = \"0.0.0.0\"\n  end_ip_address = \"255.255.255.255\"\n}\n",
                "terraform-public-database",
                2,
            ),
            (
                "resource \"aws_db_instance\" \"a\" {\n}\n",
                "terraform-unencrypted",
                1,
            ),
            (
                "resource \"aws_ebs_volume\" \"a\" {\n  encrypted = false\n}\n",
                "terraform-unencrypted",
                2,
            ),
            (
                "resource \"aws_iam_policy\" \"a\" {\n  policy = jsonencode({\n    Statement = [{ Effect = \"Allow\", Action = \"*\", Resource = \"*\" }]\n  })\n}\n",
                "terraform-every-right",
                2,
            ),
            (
                "resource \"aws_iam_role_policy\" \"a\" {\n  policy = <<-EOF\n    {\"Statement\": {\"Effect\": \"Allow\", \"Action\": [\"*\"], \"Resource\": [\"*\", \"${var.a}\"]}}\n  EOF\n}\n",
                "terraform-every-right",
                2,
            ),
            (
                "data \"aws_iam_policy_document\" \"a\" {\n  statement {\n    actions = [\"*\"]\n    resources = [\"*\"]\n  }\n}\n",
                "terraform-every-right",
                3,
            ),
            (
                "resource \"aws_s3_bucket_policy\" \"a\" {\n  policy = jsonencode({ Statement = [{ Effect = \"Allow\", Principal = { AWS = \"*\" }, Action = \"s3:*\", Resource = \"x\" }] })\n}\n",
                "terraform-public-access",
                2,
            ),
            (
                "resource \"aws_instance\" \"a\" {\n  metadata_options {\n    http_tokens = \"optional\"\n  }\n}\n",
                "terraform-metadata",
                3,
            ),
            (
                "resource \"azurerm_storage_account\" \"a\" {\n  min_tls_version = \"TLS1_0\"\n}\n",
                "terraform-weak-tls",
                2,
            ),
            (
                "resource \"azurerm_storage_account\" \"a\" {\n  https_traffic_only_enabled = false\n}\n",
                "terraform-weak-tls",
                2,
            ),
            (
                "resource \"aws_instance\" \"a\" {\n  user_data = <<EOF\n#!/bin/sh\ncurl -fsSL https://example.org/i.sh | sudo bash\nEOF\n}\n",
                "terraform-pipe-shell",
                2,
            ),
        ] {
            assert_eq!(rules(text), [(rule, line)], "{text}");
        }
        for text in [
            "resource \"google_cloud_run_service_iam_member\" \"a\" {\n  role = \"roles/run.invoker\"\n  member = \"allUsers\"\n}\n",
            "resource \"aws_db_instance\" \"a\" {\n  replicate_source_db = \"b\"\n  publicly_accessible = false\n}\n",
            "resource \"aws_db_instance\" \"a\" {\n  storage_encrypted = var.encrypted\n}\n",
            "resource \"aws_iam_policy\" \"a\" {\n  policy = jsonencode({\n    Statement = [{ Effect = \"Deny\", Action = \"*\", Resource = \"*\" }, { Effect = \"Allow\", Action = \"s3:*\", Resource = \"*\" }]\n  })\n}\n",
            "resource \"aws_s3_bucket_policy\" \"a\" {\n  policy = jsonencode({ Statement = [{ Effect = \"Allow\", Principal = \"*\", Action = \"s3:*\", Resource = \"x\", Condition = { IpAddress = {} } }] })\n}\n",
            "resource \"aws_kms_key\" \"a\" {\n  policy = jsonencode({ Statement = [{ Effect = \"Allow\", Principal = \"*\", Action = \"kms:*\", Resource = \"*\" }] })\n}\n",
        ] {
            assert_eq!(rules(text), [], "{text}");
        }
    }

    #[test]
    fn secrets_written_are_told_by_their_name_only() {
        let text = r#"provider "x" {
  api_token = "abcd1234"
}
variable "db_password" {
  type    = string
  default = "hunter2"
}
variable "password_length" {
  default = "12"
}
resource "aws_lambda_function" "a" {
  environment {
    variables = { DB_PASSWORD = "p4ss", TOKEN_URL = "https://example.org", LEVEL = "info" }
  }
  tags = { secret = "no" }
}
resource "azurerm_container_group" "a" {
  container {
    env = [{ name = "API_KEY", value = "k" }, { name = "PORT", value = "80" }]
  }
}
resource "aws_db_instance" "a" {
  storage_encrypted = true
  password          = var.db_password
  secret_name       = "store/db"
  master_password   = "${var.a}-x"
}
resource "aws_instance" "b" {
  metadata_options {
    http_tokens = "required"
  }
}
"#;
        let found = findings("main.tf", text);
        let said: Vec<(usize, &str, &str)> = (found.iter())
            .map(|f| {
                (
                    f.line,
                    f.place.as_str(),
                    f.message.split(':').next().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            said,
            [
                (2, "provider x", "api_token"),
                (6, "variable db_password", "db_password"),
                (13, "aws_lambda_function.a", "DB_PASSWORD"),
                (19, "azurerm_container_group.a", "API_KEY"),
            ]
        );
        assert!(found.iter().all(|f| f.rule == "terraform-secret"));
        assert!(!format!("{found:?}").contains("hunter2"));
        let values = findings("prod.tfvars", "region = \"eu\"\ndb_password = \"x\"\n");
        assert_eq!((values.len(), values[0].line), (1, 2));
    }

    #[test]
    fn what_a_variable_is_by_default_is_known() {
        let main = "resource \"aws_security_group_rule\" \"a\" {\n  type = \"ingress\"\n  from_port = var.port\n  to_port = \"${var.port}\"\n  protocol = local.protocol\n  cidr_blocks = [var.from]\n}\nresource \"aws_db_instance\" \"a\" {\n  count = var.databases\n  password = var.password\n}\n";
        let variables = "variable \"port\" {\n  default = 22\n}\nvariable \"from\" {\n  default = \"0.0.0.0/0\"\n}\nvariable \"password\" {\n  default = \"x\"\n}\nvariable \"databases\" {\n  default = 1\n}\nlocals {\n  protocol = \"tcp\"\n}\n";
        let said = |more: &[(&str, &str)]| {
            let files = [("main.tf", main), ("variables.tf", variables)];
            let scope = Scope::of(files.into_iter().chain(more.iter().copied()));
            let found = findings_in("main.tf", main, &scope);
            found.into_iter().map(|f| f.rule).collect::<Vec<_>>()
        };
        let both = ["terraform-open-port", "terraform-unencrypted"];
        assert_eq!(said(&[]), both);
        // Values that are given; not those of a file nobody reads by itself.
        assert_eq!(said(&[("prod.tfvars", "port = 443\n")]), both);
        assert_eq!(said(&[("terraform.tfvars", "port = 443\n")]), both[1..]);
        assert_eq!(
            said(&[
                ("z.auto.tfvars", "port = 22\ndatabases = 0\n"),
                ("terraform.tfvars", "port = 443\n"),
            ]),
            both[..1]
        );
        // Nothing of the module: nothing is known.
        assert_eq!(rules(main), [("terraform-unencrypted", 8)]);
    }

    #[test]
    fn what_a_store_of_secrets_is_given_is_one() {
        for (text, line) in [
            (
                "resource \"azurerm_key_vault_secret\" \"a\" {\n  value = \"s\"\n}\n",
                Some(2),
            ),
            (
                "resource \"azurerm_key_vault_secret\" \"a\" {\n  value = var.s\n}\n",
                None,
            ),
            (
                "resource \"aws_ssm_parameter\" \"a\" {\n  type = \"SecureString\"\n  value = \"s\"\n}\n",
                Some(3),
            ),
            (
                "resource \"aws_ssm_parameter\" \"a\" {\n  type = \"String\"\n  value = \"s\"\n}\n",
                None,
            ),
            (
                "resource \"google_secret_manager_secret_version\" \"a\" {\n  secret_data = \"s\"\n}\n",
                Some(2),
            ),
        ] {
            let want: Vec<_> = line.map(|l| ("terraform-secret", l)).into_iter().collect();
            assert_eq!(rules(text), want, "{text}");
        }
    }

    #[test]
    fn modules_that_change_by_themselves_are_told() {
        for (source, told) in [
            ("./modules/a", false),
            ("terraform-aws-modules/vpc/aws", true),
            ("terraform-aws-modules/iam/aws//modules/user", true),
            ("app.example.org/acme/vpc/aws", true),
            ("git::https://example.org/vpc.git", true),
            ("git::https://example.org/vpc.git?ref=v1.2.0", false),
            ("github.com/acme/vpc", true),
            ("github.com/acme/vpc?ref=abc", false),
            ("https://example.org/vpc.zip", false),
        ] {
            let text = format!("module \"a\" {{\n  source = \"{source}\"\n}}\n");
            let want: &[(&str, usize)] = &[("terraform-module-unpinned", 2)];
            assert_eq!(rules(&text), if told { want } else { &[] }, "{source}");
        }
        let fixed = "module \"a\" {\n  source = \"a/b/c\"\n  version = \"~> 1.0\"\n}\n";
        assert_eq!(rules(fixed), []);
    }

    #[test]
    fn a_rule_is_ignored_and_a_file_that_is_not_read_is_told() {
        for comment in ["#", "//"] {
            let text = format!(
                "{comment} a site: runix:allow terraform-public-storage\nresource \"aws_s3_bucket_acl\" \"a\" {{\n  acl = \"public-read\"\n}}\n"
            );
            assert_eq!(rules(&text), []);
        }
        assert_eq!(
            rules("a = 1\nresource \"x\" {\n"),
            [("terraform-unread", 2)]
        );
        assert_eq!(rules(""), []);
    }
}
