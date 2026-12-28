//! The page that starts a pipeline by hand: the repository and its branch or tag, then a
//! field for each parameter of the workflow it has there.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use axum::Form;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use runix_auth::{Identity, Permission};
use runix_runner::protocol::Start;
use runix_workflow::parameters::{Kind, Parameter};
use runix_workflow::{GitEvent, Workflow};
use serde::Deserialize;

use crate::ui::{esc, page};
use crate::{Shared, access};

/// How the fields of the parameters are named: beside those of the page.
const FIELD: &str = "parameter.";

#[derive(Debug, Default, Deserialize)]
pub(crate) struct Asked {
    #[serde(default)]
    repository: String,
    #[serde(default, rename = "ref")]
    reference: String,
}

/// Whoever is signed in and may start a pipeline.
async fn signed_in(server: &Shared, headers: &HeaderMap) -> Result<Identity, Box<Response>> {
    let who = {
        let mut inner = server.inner.lock().await;
        crate::ui::session(server, &mut inner, headers)
    };
    match who {
        None => Err(Box::new(crate::ui::to_login())),
        Some(who) if !who.role.can(Permission::Run) => {
            let why = format!("{} ({}) may not start a pipeline.", who.name, who.role);
            let body = format!(
                "<h1>Start a pipeline</h1><p class=\"error\">{}</p>",
                esc(&why)
            );
            Err(Box::new(page(
                StatusCode::FORBIDDEN,
                "Start",
                false,
                true,
                &body,
            )))
        }
        Some(who) => Ok(who),
    }
}

/// `GET /start`: where it would start, then what it is given.
pub(crate) async fn form(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(asked): Query<Asked>,
) -> Response {
    match signed_in(&server, &headers).await {
        Err(response) => *response,
        Ok(who) if asked.repository.trim().is_empty() => {
            shown(&server, &who, &asked, None, StatusCode::OK, None).await
        }
        Ok(who) => {
            let (code, read) = read(&server, &who, &asked).await;
            match read {
                Ok(workflow) => {
                    let given = BTreeMap::new();
                    shown(&server, &who, &asked, Some((&workflow, &given)), code, None).await
                }
                Err(why) => shown(&server, &who, &asked, None, code, Some(&why)).await,
            }
        }
    }
}

/// `POST /start`: started, then shown; or the same page, which says why not.
pub(crate) async fn start(
    State(server): State<Shared>,
    headers: HeaderMap,
    Form(fields): Form<Vec<(String, String)>>,
) -> Response {
    let who = match signed_in(&server, &headers).await {
        Ok(who) => who,
        Err(response) => return *response,
    };
    let mut asked = Asked::default();
    let mut given = BTreeMap::new();
    for (name, value) in fields {
        match name.as_str() {
            "repository" => asked.repository = value,
            "ref" => asked.reference = value,
            _ => {
                if let Some(name) = name.strip_prefix(FIELD) {
                    given.insert(name.to_owned(), value);
                }
            }
        }
    }
    let (code, read) = read(&server, &who, &asked).await;
    let workflow = match read {
        Ok(workflow) => workflow,
        Err(why) => return shown(&server, &who, &asked, None, code, Some(&why)).await,
    };
    // One left empty is an empty text; of another kind, or without a default, it is not
    // given.
    given.retain(|name, value| {
        let text = (workflow.parameters.get(name))
            .is_none_or(|p| p.kind == Kind::Text && p.options.is_empty() && p.value.is_some());
        text || !value.is_empty()
    });
    let reference = asked.reference.trim();
    let wanted = Start {
        repository: asked.repository.trim().to_owned(),
        reference: (!reference.is_empty()).then(|| reference.to_owned()),
        parameters: given.clone(),
    };
    let response = crate::starts::of(&server, wanted, GitEvent::Manual, None).await;
    let object = response.extensions().get::<crate::guard::Object>().cloned();
    let (pipeline, skipped) = crate::cron::made(response).await;
    let mut answer = match pipeline {
        Some(id) => Redirect::to(&format!("/pipelines/{id}")).into_response(),
        None => {
            let why = skipped.unwrap_or_else(|| "it starts nothing".into());
            let code = StatusCode::UNPROCESSABLE_ENTITY;
            shown(
                &server,
                &who,
                &asked,
                Some((&workflow, &given)),
                code,
                Some(&why),
            )
            .await
        }
    };
    if let Some(object) = object {
        answer.extensions_mut().insert(object);
    }
    answer
}

/// The workflow there, that somebody may start; or why not.
async fn read(
    server: &Shared,
    who: &Identity,
    asked: &Asked,
) -> (StatusCode, Result<Workflow, String>) {
    let repository = asked.repository.trim();
    if let Err(crate::Refusal(code, why)) = access::within(who, repository) {
        return (code, Err(why));
    }
    let reference = Some(asked.reference.trim()).filter(|r| !r.is_empty());
    let read = crate::starts::workflow(server, repository, reference).await;
    let read = read.and_then(|workflow| {
        runix_workflow::starts(workflow.trigger.as_ref(), &GitEvent::Manual)?;
        Ok(workflow)
    });
    let code = match read {
        Ok(_) => StatusCode::OK,
        Err(_) => StatusCode::UNPROCESSABLE_ENTITY,
    };
    (code, read)
}

/// The page: `found` is the workflow there, with the values given so far.
async fn shown(
    server: &Shared,
    who: &Identity,
    asked: &Asked,
    found: Option<(&Workflow, &BTreeMap<String, String>)>,
    code: StatusCode,
    why: Option<&str>,
) -> Response {
    let mut body =
        String::from("<a class=\"back\" href=\"/\">← Pipelines</a><h1>Start a pipeline</h1>");
    if let Some(why) = why {
        let _ = write!(body, "<p class=\"error\" role=\"alert\">{}</p>", esc(why));
    }
    let (repository, reference) = (esc(asked.repository.trim()), esc(asked.reference.trim()));
    let Some((workflow, given)) = found else {
        let known: BTreeSet<String> = {
            let inner = server.inner.lock().await;
            (inner.pipelines.iter())
                .map(|p| &p.source.repository)
                .filter(|r| who.covers(r))
                .cloned()
                .collect()
        };
        let _ = write!(
            body,
            "<form class=\"fields\" method=\"get\" action=\"/start\"><label for=\"repository\">Repository, as <code>git clone</code> takes it</label><input id=\"repository\" name=\"repository\" list=\"known\" value=\"{repository}\" required autocapitalize=\"none\" spellcheck=\"false\"><datalist id=\"known\">"
        );
        for repository in known {
            let _ = write!(body, "<option value=\"{}\">", esc(&repository));
        }
        let _ = write!(
            body,
            "</datalist><label for=\"ref\">Branch or tag (its default branch when empty)</label><input id=\"ref\" name=\"ref\" value=\"{reference}\" autocapitalize=\"none\" spellcheck=\"false\"><button>Continue</button></form>"
        );
        return page(code, "Start a pipeline", false, true, &body);
    };
    let at = if reference.is_empty() {
        "its default branch".to_owned()
    } else {
        reference.clone()
    };
    let _ = write!(
        body,
        "<p class=\"sub\">{} · {repository} @ {at}</p><form class=\"fields\" method=\"post\" action=\"/start\"><input type=\"hidden\" name=\"repository\" value=\"{repository}\"><input type=\"hidden\" name=\"ref\" value=\"{reference}\">",
        esc(&workflow.name)
    );
    for (name, parameter) in &workflow.parameters {
        field(&mut body, name, parameter, given.get(name));
    }
    body.push_str("<button>Start</button></form><p><a href=\"/start\">Another repository, or another branch</a></p>");
    page(code, "Start a pipeline", false, true, &body)
}

/// The field of a parameter: a choice when its values are known.
fn field(body: &mut String, name: &str, parameter: &Parameter, given: Option<&String>) {
    let id = esc(name);
    let value = given.or(parameter.value.as_ref());
    let _ = write!(body, "<label for=\"p-{id}\">{id}");
    if let Some(description) = &parameter.description {
        let _ = write!(body, " · {}", esc(description));
    }
    body.push_str("</label>");
    let yes_or_no = ["true".to_owned(), "false".to_owned()];
    let options: &[String] = match parameter.kind {
        Kind::Boolean => &yes_or_no,
        _ => &parameter.options,
    };
    let required = if parameter.value.is_none() {
        " required"
    } else {
        ""
    };
    if options.is_empty() {
        let kind = match parameter.kind {
            Kind::Number => "type=\"number\" step=\"any\"",
            _ => "type=\"text\"",
        };
        let _ = write!(
            body,
            "<input id=\"p-{id}\" name=\"{FIELD}{id}\" {kind} value=\"{}\"{required}>",
            value.map(|v| esc(v)).unwrap_or_default()
        );
        return;
    }
    let _ = write!(
        body,
        "<select id=\"p-{id}\" name=\"{FIELD}{id}\"{required}>"
    );
    if value.is_none() {
        body.push_str("<option value=\"\">Choose…</option>");
    }
    for option in options {
        let chosen = if value == Some(option) {
            " selected"
        } else {
            ""
        };
        let _ = write!(body, "<option{chosen}>{}</option>", esc(option));
    }
    body.push_str("</select>");
}
