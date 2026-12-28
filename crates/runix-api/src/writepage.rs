//! The page that has the assistant of the server write a workflow, or change one: for
//! whoever has no terminal at hand. What it wrote stays in the page, to be copied or changed
//! again; nothing is started, nor written in a repository.

use std::fmt::Write as _;

use axum::Form;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use runix_auth::Permission;
use runix_runner::protocol::{Wish, Written};

use crate::Shared;
use crate::ui::{esc, page};

#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct Asked {
    #[serde(default)]
    wish: String,
    #[serde(default)]
    workflow: String,
}

/// Whoever is signed in and may have the assistant work; the page that says no otherwise.
async fn refused(server: &Shared, headers: &HeaderMap) -> Option<Response> {
    let who = {
        let mut inner = server.inner.lock().await;
        crate::ui::session(server, &mut inner, headers)
    };
    let Some(who) = who else {
        return Some(crate::ui::to_login());
    };
    (!who.role.can(Permission::Run)).then(|| {
        let why = format!("{} ({}) may not ask the assistant.", who.name, who.role);
        shown(&Asked::default(), StatusCode::FORBIDDEN, Err(&why))
    })
}

/// `GET /write`.
pub(crate) async fn form(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if let Some(no) = refused(&server, &headers).await {
        return no;
    }
    match crate::assistant::allowed(&server, crate::AssistantAbout::Workflows) {
        Ok(_) => shown(&Asked::default(), StatusCode::OK, Ok(None)),
        Err(crate::Refusal(code, why)) => shown(&Asked::default(), code, Err(&why)),
    }
}

/// `POST /write`: what the assistant wrote, or why there is none and what was asked.
pub(crate) async fn write(
    State(server): State<Shared>,
    headers: HeaderMap,
    Form(asked): Form<Asked>,
) -> Response {
    if let Some(no) = refused(&server, &headers).await {
        return no;
    }
    // A browser sends the lines of a text with a carriage return.
    let current = asked.workflow.replace("\r\n", "\n");
    let wish = Wish {
        wish: asked.wish.clone(),
        current: (!current.trim().is_empty()).then_some(current),
    };
    match crate::assistant::written(&server, &wish).await {
        Ok(written) => shown(&asked, StatusCode::OK, Ok(Some(&written))),
        Err(crate::Refusal(code, why)) => shown(&asked, code, Err(&why)),
    }
}

fn shown(asked: &Asked, code: StatusCode, said: Result<Option<&Written>, &str>) -> Response {
    let mut body =
        String::from("<a class=\"back\" href=\"/\">← Pipelines</a><h1>Write a workflow</h1>");
    let (wish, workflow) = match said {
        Ok(Some(written)) => {
            let _ = write!(
                body,
                "<p class=\"sub\">Written by {}, a model. RUNIX reads it, and started nothing: read it, then keep it as <code>.runix/pipeline.yml</code> in your repository.</p>",
                esc(&written.model)
            );
            if let Ok(workflow) = runix_workflow::parse(&written.workflow) {
                let plan = runix_workflow::plan(&workflow, &runix_workflow::Context::default());
                body.push_str("<ul class=\"list\">");
                for job in plan.jobs.iter().take(50) {
                    let _ = write!(
                        body,
                        "<li class=\"card\"><span class=\"name\">{}</span><p class=\"meta\">on {} · {} step{}</p></li>",
                        esc(&job.id),
                        esc(&job.target),
                        job.steps.len(),
                        if job.steps.len() == 1 { "" } else { "s" }
                    );
                }
                body.push_str("</ul>");
            }
            ("", written.workflow.as_str())
        }
        Ok(None) => {
            body.push_str("<p class=\"sub\">Say what it should do. The model of the server gets these words, and the workflow to change if you give one. Nothing is started.</p>");
            ("", "")
        }
        Err(why) => {
            let _ = write!(body, "<p class=\"error\" role=\"alert\">{}</p>", esc(why));
            (asked.wish.as_str(), asked.workflow.as_str())
        }
    };
    let again = !workflow.is_empty() && said.is_ok();
    // The line break after each tag is the one HTML leaves out.
    let _ = write!(
        body,
        "<form class=\"fields\" method=\"post\" action=\"/write\"><label for=\"wish\">{}</label><textarea id=\"wish\" name=\"wish\" rows=\"4\" maxlength=\"4000\" required placeholder=\"Test on stable and beta, then keep the binary\">\n{}</textarea><label for=\"workflow\">{}</label><textarea id=\"workflow\" class=\"code\" name=\"workflow\" rows=\"{}\" autocapitalize=\"none\" spellcheck=\"false\">\n{}</textarea><button>{}</button></form>",
        if again {
            "What to change in it"
        } else {
            "What it should do"
        },
        esc(wish),
        if again {
            "The workflow, to copy"
        } else {
            "The workflow to change (a new one when empty)"
        },
        workflow.lines().count().clamp(6, 30),
        esc(workflow),
        if again { "Change it" } else { "Write it" }
    );
    page(code, "Write a workflow", false, true, &body)
}
