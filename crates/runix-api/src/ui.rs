//! The web interface of the server: the pipelines, their jobs, their logs and the
//! agents, rendered as HTML by the server itself. No JavaScript, but for a device to be
//! told (`devices`), which a browser leaves to scripts alone: a page that shows
//! something still running reloads itself every few seconds. Mobile first, nothing
//! wider than the screen.
//!
//! One signs in with a token of the server; the session is a random secret in an
//! `HttpOnly`, `SameSite=Strict` cookie, of which the server keeps only the SHA-256.

use crate::plural;
use std::fmt::Write;
use std::time::{Duration, Instant};

use axum::Form;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use runix_deploy::DeployRequest;
use runix_executor::{Outcome, Status, Stream};
use runix_runner::phases::Phase;
use runix_runner::protocol::{self, JobState, PipelineView};

use crate::levels::Level;
use crate::runners::Turn;
use crate::{Inner, Shared, hash, same, secret, view};

/// How long a session lasts.
const SESSION: Duration = Duration::from_secs(12 * 3600);
const COOKIE: &str = "runix_session";
/// The page somebody wanted, for once they are signed in.
const WANTED: &str = "runix_wanted";

pub(crate) struct Session {
    secret: [u8; 32],
    until: Instant,
    opened: Opened,
    /// Who opened it.
    who: runix_auth::Identity,
}

/// What a session was opened with: it ends with it.
#[derive(Clone, Copy)]
pub(crate) enum Opened {
    /// A token, by its SHA-256.
    Token([u8; 32]),
    /// An identity provider, by the SHA-256 of its settings ([`provider`]).
    Provider([u8; 32]),
}

/// The settings of an identity provider: a server started with others (someone no longer
/// allowed, another role) does not keep the sessions opened with those.
pub(crate) fn provider(settings: &impl std::fmt::Debug) -> [u8; 32] {
    hash(&format!("{settings:?}"))
}

/// The sessions the database has that this server takes.
pub(crate) fn kept(config: &crate::Config, stored: Vec<runix_db::WebSession>) -> Vec<Session> {
    let providers = [
        config.oidc.as_ref().map(provider),
        config.github.as_ref().map(provider),
    ];
    (stored.into_iter())
        .filter_map(|s| {
            let with = <[u8; 32]>::try_from(s.opened_with).ok()?;
            Some(Session {
                secret: s.secret.try_into().ok()?,
                until: Instant::now() + s.left,
                opened: match s.provider {
                    true if providers.contains(&Some(with)) => Opened::Provider(with),
                    true => return None,
                    // Asked for at each request ([`session`]).
                    false => Opened::Token(with),
                },
                who: s.who,
            })
        })
        .collect()
}

const CSS: &str = r#":root{--bg:#06090b;--panel:#0e1418;--line:#1a252c;--fg:#e8f1f2;--muted:#93a4ae;--dim:#7a8c96;--green:#00ff9d;--teal:#19e3d2;--amber:#ffc24b;--red:#ff5468;--blue:#5aa9ff;--violet:#b48cff;--orange:#ff9d5c;--mono:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;color-scheme:dark}
*,*::before,*::after{box-sizing:border-box}
html{-webkit-text-size-adjust:100%;text-size-adjust:100%;background:var(--bg)}
body{margin:0;min-width:0;font:400 16px/1.55 system-ui,-apple-system,"Segoe UI",Roboto,sans-serif;color:var(--fg);background:var(--bg);overflow-wrap:anywhere;-webkit-font-smoothing:antialiased}
a{color:inherit}
:focus-visible{outline:2px solid var(--green);outline-offset:3px;border-radius:6px}
.top{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:8px 12px;padding:12px 16px;border-bottom:1px solid var(--line)}
.brand{white-space:nowrap;font-weight:700;letter-spacing:.08em;text-decoration:none;background:linear-gradient(100deg,#00ff9d,#19e3d2);-webkit-background-clip:text;background-clip:text;color:transparent}
main{width:100%;max-width:960px;margin:0 auto;padding:20px 16px 48px}
h1{font-size:1.4rem;line-height:1.25;margin:0 0 6px}
h2{font-size:1rem;margin:28px 0 10px;color:var(--muted);text-transform:uppercase;letter-spacing:.08em}
p{margin:0}
.sub{color:var(--muted);font-size:.9rem}
.back{display:inline-block;margin-bottom:12px;color:var(--muted);text-decoration:none}
.list{display:grid;gap:10px;margin:0;padding:0;list-style:none}
.card{display:block;min-width:0;padding:14px;border:1px solid var(--line);border-radius:14px;background:var(--panel);text-decoration:none}
a.card:hover{border-color:#27353e}
.row{display:flex;flex-wrap:wrap;align-items:center;gap:6px 10px;min-width:0}
.name{font-weight:600;min-width:0}
.meta{margin-top:6px;color:var(--dim);font-size:.85rem}
.why{margin-top:6px;color:var(--muted);font-size:.9rem}
.badge{display:inline-block;padding:1px 9px;border-radius:99px;border:1px solid currentColor;font-size:.78rem;font-weight:600;white-space:nowrap}
.ok{color:var(--green)}.bad{color:var(--red)}.run{color:var(--blue)}.wait{color:var(--amber)}.sim{color:var(--violet)}.off{color:var(--dim)}.warn{color:var(--orange)}.reuse{color:var(--teal)}
.empty{padding:18px;border:1px dashed var(--line);border-radius:14px;color:var(--muted)}
.log{margin:14px 0 0;padding:14px;border:1px solid var(--line);border-radius:14px;background:#030506;font:13px/1.55 var(--mono);white-space:pre-wrap;overflow-wrap:anywhere}
.nav{display:flex;flex-wrap:wrap;align-items:center;justify-content:flex-end;gap:6px 14px}.nav a,.nav button{white-space:nowrap}.nav a{color:var(--muted);text-decoration:none;font-size:.95rem}
form.filters{display:grid;gap:10px;margin:8px 0 0}@media (min-width:720px){form.filters{grid-template-columns:repeat(3,1fr) auto;align-items:end}form.filters.four{grid-template-columns:repeat(4,1fr) auto}}
.actions{margin-top:24px;display:grid;gap:8px;justify-items:start}
.files{margin:10px 0 0;padding:0;list-style:none;display:grid;gap:6px}.files a{color:var(--teal)}
.env{margin:0;display:grid;grid-template-columns:minmax(0,1fr);gap:2px 14px;font-family:var(--mono);font-size:.85rem}.env dt{color:var(--teal);overflow-wrap:anywhere}.env dd{margin:0 0 8px;overflow-wrap:anywhere;white-space:pre-wrap}
@media(min-width:640px){.env{grid-template-columns:minmax(0,16rem) minmax(0,1fr);gap:6px 14px}.env dd{margin:0}}
.log .runix{color:var(--teal)}.log .err{color:var(--red)}
form.login{display:grid;gap:12px;max-width:420px;margin:12vh auto 0}form.fields{display:grid;gap:10px;max-width:560px;margin:18px 0}form.fields button{margin-top:8px;justify-self:start}.meta a.start{color:var(--teal)}
label{color:var(--muted);font-size:.9rem}
[hidden]{display:none!important}.ticks{display:grid;grid-template-columns:repeat(auto-fill,minmax(8.5rem,1fr));gap:4px 14px;width:100%}.ticks label{display:flex;align-items:center;gap:8px;min-height:40px;color:var(--fg)}.ticks input{width:18px;height:18px;flex:none;accent-color:var(--green)}
input,textarea{width:100%;padding:12px 14px;border:1px solid #27353e;border-radius:12px;background:var(--panel);color:var(--fg);font:inherit}
textarea{resize:vertical}textarea.code{font:13px/1.55 var(--mono);white-space:pre;overflow-x:auto}
button{padding:10px 16px;border:0;border-radius:12px;background:var(--green);color:#02130c;font:inherit;font-weight:600;cursor:pointer}
.quiet.button{display:inline-block;border-radius:12px;text-decoration:none}.quiet.button,button.quiet{padding:8px 12px;background:transparent;color:var(--muted);border:1px solid var(--line)}
.error{color:var(--red)}
.dag{margin:0;padding:8px;border:1px solid var(--line);border-radius:14px;background:#030506;overflow-x:auto}.dag svg{display:block}.dag.fit svg{max-width:100%;height:auto}.zoom{margin-left:auto}.dag rect{fill:var(--panel);stroke:currentColor;stroke-width:1.5}.dag .opt rect{stroke-dasharray:5 4}.dag text{fill:var(--fg);font:600 13px system-ui,-apple-system,"Segoe UI",Roboto,sans-serif}.dag text.t2{fill:var(--dim);font-weight:400;font-size:11px}.dag .e{fill:none;stroke:#3a4a55;stroke-width:1.5}.dag .head{fill:#3a4a55}.dag a:hover rect,.dag a:focus rect{fill:#15202a}
.log .ln{display:inline-block;min-width:5ch;margin-right:12px;color:var(--dim);text-align:right;text-decoration:none;user-select:none}.log>span{display:block;padding-left:calc(5ch + 12px);text-indent:calc(-5ch - 12px)}.log .ln{text-indent:0}.log>span:target{background:#15202a}.log .ts{margin-right:10px;color:var(--dim);font-size:.92em;user-select:none}.log mark{background:#5c4a00;color:inherit;border-radius:3px}
.a-b{font-weight:700}.a-d{opacity:.7}.a-i{font-style:italic}.a-u{text-decoration:underline}.f0{color:#5c6a72}.f1{color:#ff5468}.f2{color:#00e08a}.f3{color:#ffc24b}.f4{color:#5aa9ff}.f5{color:#d07cff}.f6{color:#19e3d2}.f7{color:#cfd8dc}.f8{color:#7a8c96}.f9{color:#ff8a98}.f10{color:#5dffb8}.f11{color:#ffd98a}.f12{color:#93c5ff}.f13{color:#e2a8ff}.f14{color:#7ff3e8}.f15{color:#fff}.g0{background:#1a252c}.g1{background:#5a1420}.g2{background:#0b4a30}.g3{background:#5c4a00}.g4{background:#123a66}.g5{background:#4a1f66}.g6{background:#0b4a46}.g7{background:#55626a}
form.logs{display:grid;gap:10px;margin:8px 0 0}@media (min-width:720px){form.logs{grid-template-columns:1fr 11rem 12rem auto;align-items:end}}.log .lv-error{box-shadow:inset 3px 0 var(--red)}.log .lv-warning{box-shadow:inset 3px 0 var(--amber)}.log .lv-debug{opacity:.7}.log .kv{margin-left:12px;color:var(--muted);overflow-wrap:anywhere}.log .kv .k{color:var(--violet)}.log .ts+wbr+.kv{margin-left:0}.levels{display:flex;flex-wrap:wrap;gap:8px;margin:10px 0 0}.levels a{padding:2px 10px;border-radius:999px;font-size:.85rem;text-decoration:none}.levels .lv-error{color:var(--red);border:1px solid var(--red)}.levels .lv-warning{color:var(--amber);border:1px solid var(--amber)}select{width:100%;padding:12px 14px;border:1px solid #27353e;border-radius:12px;background:var(--panel);color:var(--fg);font:inherit}.pages{display:flex;flex-wrap:wrap;gap:6px 16px;margin-top:10px;color:var(--dim);font-size:.85rem}.pages a{color:var(--teal)}
.stats{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:10px;margin:16px 0 0;padding:0;list-style:none}.stats li{min-width:0;padding:12px 14px;border:1px solid var(--line);border-radius:14px;background:var(--panel)}.stats b{display:block;font-size:1.35rem;line-height:1.2}.stats span{color:var(--dim);font-size:.8rem}
.chart{margin:10px 0 0;padding:10px 12px 8px;border:1px solid var(--line);border-radius:14px;background:#030506}.chart svg{display:block;width:100%;height:140px;margin:4px 0}.chart .axis{display:flex;justify-content:space-between;gap:12px;color:var(--dim);font-size:.8rem}.chart .hit{fill:transparent}.chart g:hover .hit{fill:#15202a}.chart .ok{fill:var(--green)}.chart .bad{fill:var(--red)}.chart .other{fill:var(--dim)}.chart .one{fill:var(--blue)}.chart .reused{fill:var(--teal)}.chart .machine{fill:var(--violet)}.chart .download{fill:var(--blue)}.chart .build{fill:var(--violet)}.chart .test{fill:var(--teal)}.chart .cpu{fill:var(--orange)}.chart .used{fill:var(--green)}.chart .wait{fill:var(--amber)}.chart .memory{fill:var(--blue)}.chart .release{fill:var(--orange)}.chart .rollback{fill:var(--amber)}.chart .line{fill:none;stroke:var(--blue);stroke-width:2;stroke-linejoin:round;vector-effect:non-scaling-stroke;pointer-events:none}.chart line{stroke:var(--line);stroke-width:1;vector-effect:non-scaling-stroke}.chart .base{stroke:#3a4a55}.legend{display:flex;flex-wrap:wrap;align-items:center;gap:4px 8px;margin:8px 0 0;color:var(--muted);font-size:.85rem}.legend span{display:inline-flex;align-items:center;gap:6px;margin-right:10px;white-space:nowrap}.legend .key{display:inline-block;width:10px;height:10px;border-radius:2px}.key.ok{background:var(--green)}.key.bad{background:var(--red)}.key.other{background:var(--dim)}.key.rollback{background:var(--amber)}.key.download{background:var(--blue)}.key.build{background:var(--violet)}.key.test{background:var(--teal)}.levels .pill{padding:2px 10px;border-radius:999px;font-size:.85rem;text-decoration:none;color:var(--muted);border:1px solid var(--line)}.levels b.pill{color:var(--fg);border-color:var(--teal);font-weight:500}.scroll{overflow-x:auto;margin-top:12px}.chart figcaption{color:var(--muted);font-size:.85rem;margin-bottom:6px}.figs{border-collapse:collapse;width:100%;font-size:.85rem}.figs th,.figs td{padding:6px 10px;border-bottom:1px solid var(--line);text-align:right;white-space:nowrap}.figs th:first-child,.figs td:first-child{text-align:left}.figs th{color:var(--dim);font-weight:500}
@media (min-width:720px){.stats{grid-template-columns:repeat(4,minmax(0,1fr))}}
@media (min-width:720px){main{padding:32px 24px 64px}h1{font-size:1.8rem}.list.two{grid-template-columns:1fr 1fr}}
@media (prefers-reduced-motion:no-preference){.dag .run rect{animation:pulse 1.2s infinite}.run::before{content:"";display:inline-block;width:6px;height:6px;margin-right:6px;border-radius:50%;background:currentColor;vertical-align:middle;animation:pulse 1.2s infinite}@keyframes pulse{50%{opacity:.25}}}
"#;

const ICON: &str = "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 32 32'%3E%3Crect width='32' height='32' rx='8' fill='%2306090b'/%3E%3Cpath d='M9 23V9h8a4 4 0 0 1 0 8h-8m8 0 6 6' stroke='%2300ff9d' stroke-width='3' fill='none' stroke-linecap='round' stroke-linejoin='round'/%3E%3C/svg%3E";

/// Text made safe for HTML.
pub(crate) fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// A page, with the headers every page of the interface carries.
pub(crate) fn page(
    code: StatusCode,
    title: &str,
    refresh: bool,
    signed_in: bool,
    body: &str,
) -> Response {
    let mut html = String::from("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">");
    html.push_str("<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">");
    if refresh {
        html.push_str("<meta http-equiv=\"refresh\" content=\"3\">");
    }
    let _ = write!(
        html,
        "<title>{} · RUNIX</title><meta name=\"theme-color\" content=\"#06090b\"><link rel=\"manifest\" href=\"/manifest.webmanifest\"><link rel=\"apple-touch-icon\" href=\"/icons/apple-touch-icon.png\"><link rel=\"icon\" href=\"{ICON}\"><link rel=\"stylesheet\" href=\"/ui.css\"></head><body><header class=\"top\"><a class=\"brand\" href=\"/\">RUNIX</a>",
        esc(title)
    );
    if signed_in {
        html.push_str("<nav class=\"nav\"><a href=\"/environments\">Deploys</a><a href=\"/releases\">Releases</a><a href=\"/tests\">Tests</a><a href=\"/analytics\">Analytics</a><a href=\"/notifications\">Notifications</a><form method=\"post\" action=\"/logout\"><button class=\"quiet\">Sign out</button></form></nav>");
    }
    let _ = write!(html, "</header><main>{body}</main></body></html>");
    let mut response = (code, html).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; style-src 'self'; img-src 'self' data:; manifest-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
        ),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub(crate) async fn css() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        CSS,
    )
        .into_response()
}

fn cookie(headers: &HeaderMap) -> Option<&str> {
    cookie_named(headers, COOKIE)
}

fn cookie_named<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|pair| pair.trim().strip_prefix(name)?.strip_prefix('='))
}

/// Whether the request comes with a valid session.
pub(crate) fn signed_in(server: &crate::Server, inner: &mut Inner, headers: &HeaderMap) -> bool {
    session(server, inner, headers).is_some()
}

/// Who the session of the request was opened by, if it is open. The token it was opened
/// with is asked again each time: revoked, expired or its team removed, the session ends
/// with it.
pub(crate) fn session(
    server: &crate::Server,
    inner: &mut Inner,
    headers: &HeaderMap,
) -> Option<runix_auth::Identity> {
    let now = Instant::now();
    inner.sessions.retain(|s| s.until > now);
    let given = hash(cookie(headers)?);
    let at = inner
        .sessions
        .iter()
        .position(|s| same(&s.secret, &given))?;
    let Opened::Token(token) = &inner.sessions[at].opened else {
        return Some(inner.sessions[at].who.clone());
    };
    let who = server.holder(token);
    if who.is_none() {
        inner.sessions.remove(at);
    }
    who
}

/// Who the session of the request was opened by, with what, and the SHA-256 of its cookie.
pub(crate) fn opened(
    server: &crate::Server,
    inner: &mut Inner,
    headers: &HeaderMap,
) -> Option<(runix_auth::Identity, Opened, [u8; 32])> {
    let who = session(server, inner, headers)?;
    let given = hash(cookie(headers)?);
    let one = inner.sessions.iter().find(|s| same(&s.secret, &given))?;
    Some((who, one.opened, given))
}

/// The sessions opened with a token that was revoked, or whose team changed, end.
pub(crate) async fn end_sessions(server: &crate::Server, name: &str) {
    (server.inner.lock().await.sessions).retain(|s| s.who.name != name);
    if let Some(db) = &server.db
        && let Err(e) = db.end_web_sessions_of(name).await
    {
        tracing::warn!("the web sessions of {name} are still in the database: {e}");
    }
}

pub(crate) fn to_login() -> Response {
    Redirect::to("/login").into_response()
}

/// Whether an address is a page of this server, that a cookie can hold.
fn a_page(path: &str) -> bool {
    path.len() <= 1000
        && path.starts_with('/')
        && !path.starts_with("//")
        && path
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b';' | b',' | b'"' | b'\\'))
}

/// To sign in, then to the page that was asked: the one a notification opens, a link
/// somebody was sent.
pub(crate) fn sign_in_for(request: &axum::extract::Request) -> Response {
    let mut response = to_login();
    let page = request.uri().path_and_query().map_or("/", |p| p.as_str());
    if request.method() == axum::http::Method::GET && page != "/" && a_page(page) {
        let kept = format!("{WANTED}={page}; HttpOnly; SameSite=Lax; Path=/login; Max-Age=600");
        if let Ok(value) = HeaderValue::from_str(&kept) {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    response
}

fn login_page(server: &Shared, code: StatusCode, error: Option<&str>) -> Response {
    let mut body = String::from(
        "<form class=\"login\" method=\"post\" action=\"/login\"><h1>Sign in</h1><p class=\"sub\">With a token of this RUNIX server.</p>",
    );
    if let Some(error) = error {
        let _ = write!(body, "<p class=\"error\" role=\"alert\">{}</p>", esc(error));
    }
    body.push_str("<label for=\"token\">Token</label><input id=\"token\" name=\"token\" type=\"password\" autocomplete=\"current-password\" required autofocus><button>Sign in</button>");
    if server.config.oidc.is_some() {
        body.push_str("<p class=\"sub\">Or <a href=\"/login/oidc\">sign in with your identity provider</a>.</p>");
    }
    if server.config.github.is_some() {
        body.push_str("<p class=\"sub\">Or <a href=\"/login/github\">sign in with GitHub</a>.</p>");
    }
    body.push_str("</form>");
    page(code, "Sign in", false, false, &body)
}

/// The sign-in page, saying why signing in did not go through.
pub(crate) fn login_refused(server: &Shared, code: StatusCode, why: &str) -> Response {
    login_page(server, code, Some(why))
}

pub(crate) async fn login_form(State(server): State<Shared>) -> Response {
    login_page(&server, StatusCode::OK, None)
}

#[derive(serde::Deserialize)]
pub(crate) struct Login {
    token: String,
}

/// A session opened for `who`, its
/// cookie set on the way to the overview. Come back from an identity provider
/// (`from_elsewhere`), on a page that goes on by itself rather than a redirection: the
/// navigation began on another site, and the cookie (`SameSite=Strict`) is sent only from
/// the next page on.
pub(crate) async fn open_session(
    server: &Shared,
    headers: &HeaderMap,
    who: runix_auth::Identity,
    opened: Opened,
    from_elsewhere: bool,
) -> Response {
    let name = who.name.clone();
    let Ok(value) = secret() else {
        return login_refused(
            server,
            StatusCode::INTERNAL_SERVER_ERROR,
            "No randomness on this server.",
        );
    };
    if let Some(db) = &server.db {
        let (Opened::Token(with) | Opened::Provider(with)) = opened;
        let session = runix_db::WebSession {
            secret: hash(&value).to_vec(),
            who: who.clone(),
            opened_with: with.to_vec(),
            provider: matches!(opened, Opened::Provider(_)),
            left: SESSION,
        };
        // Not kept, it is open all the same: until this server stops.
        if let Err(e) = db.save_web_session(&session).await {
            tracing::warn!("a web session of {name} is not kept: {e}");
        }
    }
    server.inner.lock().await.sessions.push(Session {
        secret: hash(&value),
        until: Instant::now() + SESSION,
        opened,
        who,
    });
    // Secure when the server is reached over HTTPS through a proxy.
    let secure = headers
        .get("x-forwarded-proto")
        .is_some_and(|v| v.as_bytes() == b"https");
    let set = format!(
        "{COOKIE}={value}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}{}",
        SESSION.as_secs(),
        if secure { "; Secure" } else { "" }
    );
    let to = cookie_named(headers, WANTED)
        .filter(|page| a_page(page))
        .unwrap_or("/");
    let mut response = if from_elsewhere {
        let mut response = page(
            StatusCode::OK,
            "Signed in",
            false,
            false,
            &format!(
                "<section class=\"login\"><h1>Signed in</h1><p class=\"sub\">As {}. <a href=\"{}\">Go on</a>.</p></section>",
                esc(&name),
                esc(to)
            ),
        );
        if let Ok(value) = HeaderValue::from_str(&format!("0; url={to}")) {
            response.headers_mut().insert("refresh", value);
        }
        response
    } else {
        Redirect::to(to).into_response()
    };
    if let Ok(v) = HeaderValue::from_str(&set) {
        response.headers_mut().insert(header::SET_COOKIE, v);
    }
    if to != "/" {
        let done = format!("{WANTED}=; HttpOnly; SameSite=Lax; Path=/login; Max-Age=0");
        if let Ok(value) = HeaderValue::from_str(&done) {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    response
}

pub(crate) async fn login(
    State(server): State<Shared>,
    headers: HeaderMap,
    Form(form): Form<Login>,
) -> Response {
    let Some(who) = server.identity(&form.token) else {
        let mut refused = login_refused(
            &server,
            StatusCode::UNAUTHORIZED,
            "This token is not valid here.",
        );
        refused
            .extensions_mut()
            .insert(crate::guard::Tried(hash(&form.token)));
        return refused;
    };
    open_session(
        &server,
        &headers,
        who,
        Opened::Token(hash(&form.token)),
        false,
    )
    .await
}

pub(crate) async fn logout(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if let Some(value) = cookie(&headers) {
        let given = hash(value);
        server
            .inner
            .lock()
            .await
            .sessions
            .retain(|s| !same(&s.secret, &given));
        if let Some(db) = &server.db
            && let Err(e) = db.end_web_session(&given).await
        {
            tracing::warn!("a web session that ended is still in the database: {e}");
        }
        server
            .devices
            .signed_out(&given, cookie_named(&headers, crate::devices::COOKIE));
        server
            .persist_quietly(&mut *server.inner.lock().await)
            .await;
    }
    let mut response = Redirect::to("/login").into_response();
    for ended in [
        "runix_session=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0",
        "runix_device=; HttpOnly; SameSite=Strict; Path=/logout; Max-Age=0",
    ] {
        (response.headers_mut()).append(header::SET_COOKIE, HeaderValue::from_static(ended));
    }
    // This browser is told of nothing more.
    response
        .headers_mut()
        .insert("clear-site-data", HeaderValue::from_static("\"storage\""));
    response
}

/// The class and the word of a job state.
fn state_badge(state: &JobState) -> (&'static str, &'static str) {
    match state {
        JobState::Queued => ("off", "queued"),
        JobState::Running => ("run", "running"),
        JobState::Done(status) => match status {
            Status::Passed => ("ok", "passed"),
            Status::Failed { .. } => ("bad", "failed"),
            Status::TimedOut { .. } => ("bad", "timed out"),
            Status::Simulated => ("sim", "simulated"),
            Status::Skipped(_) => ("off", "skipped"),
            Status::Unavailable(_) => ("warn", "unavailable"),
            Status::WaitingApproval => ("wait", "waiting for approval"),
            Status::Reused(_) => ("reuse", "reused"),
            Status::Cancelled(_) => ("off", "cancelled"),
        },
    }
}

fn outcome_badge(outcome: Option<Outcome>) -> (&'static str, &'static str) {
    match outcome {
        None => ("run", "running"),
        Some(Outcome::Passed) => ("ok", "passed"),
        Some(Outcome::Failed) => ("bad", "failed"),
        Some(Outcome::Hybrid) => ("sim", "hybrid"),
        Some(Outcome::Waiting) => ("wait", "waiting for approval"),
        Some(Outcome::Cancelled) => ("off", "cancelled"),
    }
}

pub(crate) fn badge(out: &mut String, (class, word): (&str, &str)) {
    let _ = write!(out, "<span class=\"badge {class}\">{word}</span>");
}

/// `1.2 MB`, `640 B`.
fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// A file of an artifact, for a signed-in person.
pub(crate) async fn download(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((pipeline, job, name, path)): Path<(u64, usize, String, String)>,
) -> Response {
    if !signed_in(&server, &mut *server.inner.lock().await, &headers) {
        return to_login();
    }
    crate::artifacts::download(&server, &headers, pipeline, job, &name, &path).await
}

fn release_badge(release: &runix_runner::protocol::Release) -> (&'static str, &'static str) {
    use runix_runner::protocol::ReleaseState;
    if release.simulated {
        return ("sim", "simulated");
    }
    match release.state {
        ReleaseState::Draft => ("off", "draft"),
        ReleaseState::Published => ("ok", "published"),
        ReleaseState::Unpublished => ("warn", "unpublished"),
    }
}

/// The colour of an event.
fn event_badge(event: &str) -> &'static str {
    match event {
        "failed" | "security" | "stuck" | "incident" | "alert" => "bad",
        "passed" | "deployment" => "ok",
        "cancelled" => "off",
        _ => "wait",
    }
}

/// The events the server noticed, the newest first: what is told to the channels of
/// `--notify`, here whether or not there are any; `?event=failed` for one kind.
pub(crate) async fn notifications(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(asked): Query<crate::EventQuery>,
) -> Response {
    let mut inner = server.inner.lock().await;
    let Some(who) = session(&server, &mut inner, &headers) else {
        return to_login();
    };
    inner.sweep(server.config.offline_after);
    inner.explain();
    server.persist_quietly(&mut inner).await;
    drop(inner);
    let event = asked
        .event
        .as_deref()
        .filter(|e| runix_notifications::EVENTS.contains(e));
    let all = crate::notify::noticed(&server, &who, None);
    let mut body = format!(
        "<a class=\"back\" href=\"/\">← Pipelines</a><h1>Notifications</h1><p class=\"sub\">What the server noticed, the newest first (the last {} are kept): what it tells its channels, if it has any, and <a href=\"#on-this-device\">this device</a> if you ask.</p>",
        crate::notify::NOTICES
    );
    let shown = |mut body: String| {
        body.push_str(&crate::devices::section(&server, &who));
        let mut response = page(StatusCode::OK, "Notifications", false, true, &body);
        // The only page with a script, that speaks to this server alone.
        response.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(
                "default-src 'none'; style-src 'self'; img-src 'self' data:; manifest-src 'self'; script-src 'self'; worker-src 'self'; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
            ),
        );
        response
    };
    if all.is_empty() {
        body.push_str("<p class=\"empty\">Nothing noticed yet: a pipeline that ends, a job that waits for an approval or is stuck, a deployment, a runner that goes offline…</p>");
        return shown(body);
    }
    // One pill a kind there is, with how many.
    body.push_str("<p class=\"levels\">");
    let pill = |body: &mut String, href: &str, word: &str, current: bool| {
        let _ = if current {
            write!(body, "<b class=\"pill\">{word}</b> ")
        } else {
            write!(body, "<a class=\"pill\" href=\"{href}\">{word}</a> ")
        };
    };
    pill(
        &mut body,
        "/notifications",
        &format!("all {}", all.len()),
        event.is_none(),
    );
    for kind in runix_notifications::EVENTS {
        let count = all.iter().filter(|n| n.event == kind).count();
        if count > 0 {
            pill(
                &mut body,
                &format!("/notifications?event={kind}"),
                &format!("{kind} {count}"),
                event == Some(kind),
            );
        }
    }
    body.push_str("</p><ul class=\"list\">");
    for n in all.iter().filter(|n| event.is_none_or(|e| n.event == e)) {
        let (open, close) = match &n.path {
            Some(path) => (format!("<a class=\"card\" href=\"{}\">", esc(path)), "</a>"),
            None => ("<div class=\"card\">".to_owned(), "</div>"),
        };
        let _ = write!(
            body,
            "<li>{open}<div class=\"row\"><span class=\"name\">{}</span>",
            esc(&n.title)
        );
        badge(&mut body, (event_badge(&n.event), &n.event));
        let _ = write!(
            body,
            "</div><p class=\"meta\">{} · {}</p>{close}</li>",
            esc(&n.text).replace('\n', "<br>"),
            esc(&crate::guard::iso8601(n.at / 1000))
        );
    }
    body.push_str("</ul>");
    shown(body)
}

/// An alert: what is wrong, since when, who is on it; with `take`, the button of
/// whoever takes it.
fn alert(body: &mut String, a: &runix_runner::protocol::AlertView, take: bool) {
    let class = match (a.until, a.alert.severity.as_str()) {
        (Some(_), _) => "off",
        (None, "critical") => "bad",
        (None, "warning") => "warn",
        _ => "off",
    };
    let _ = write!(
        body,
        "<li class=\"card\"><div class=\"row\"><span class=\"name\">{}</span>",
        esc(&a.alert.name)
    );
    badge(body, (class, a.alert.severity.as_str()));
    let _ = write!(body, "</div><p class=\"why\">{}</p>", esc(&a.alert.summary));
    if let (Some(id), Some(since)) = (a.id, a.since) {
        let _ = write!(
            body,
            "<p class=\"meta\">#{id} · since {}",
            esc(&crate::guard::iso8601(since / 1000))
        );
        if let Some(until) = a.until {
            let _ = write!(
                body,
                " · over after {}",
                crate::notify::span(until.saturating_sub(since))
            );
        }
        if let Some(on) = &a.acknowledged {
            let _ = write!(body, " · {} is on it", esc(&on.by));
            if let Some(note) = &on.note {
                let _ = write!(body, ": {}", esc(note));
            }
        }
        body.push_str("</p>");
        if take && a.until.is_none() && a.acknowledged.is_none() {
            let _ = write!(
                body,
                "<form class=\"actions\" method=\"post\" action=\"/alerts/{id}/acknowledge\"><button class=\"quiet\">I am on it</button></form>"
            );
        }
    }
    body.push_str("</li>");
}

/// The alerts: what is wrong now, then those that are over, the latest first.
pub(crate) async fn alerts(State(server): State<Shared>, headers: HeaderMap) -> Response {
    let now = crate::alerts::now(&server).await;
    let mut inner = server.inner.lock().await;
    let Some(who) = session(&server, &mut inner, &headers) else {
        return to_login();
    };
    let takes = who.role.can(runix_auth::Permission::Deploy);
    let mut body = String::from(
        "<a class=\"back\" href=\"/\">← Pipelines</a><h1>Alerts</h1><p class=\"sub\">What is wrong with the server, its machines and its queue, by the rules RUNIX has built in and those of <code>--notify</code>.</p><h2>Now</h2>",
    );
    if now.is_empty() {
        body.push_str("<p class=\"empty\">No alert: all is well.</p>");
    } else {
        body.push_str("<ul class=\"list\">");
        for a in &now {
            alert(&mut body, a, takes);
        }
        body.push_str("</ul>");
    }
    let mut over = inner
        .alerts
        .iter()
        .rev()
        .filter(|a| a.until.is_some())
        .take(100)
        .peekable();
    if over.peek().is_some() {
        body.push_str("<h2>Over</h2><ul class=\"list\">");
        for a in over {
            alert(&mut body, a, false);
        }
        body.push_str("</ul>");
    }
    page(StatusCode::OK, "Alerts", false, true, &body)
}

/// The person signed in is on an alert.
pub(crate) async fn alert_acknowledge(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    let mut inner = server.inner.lock().await;
    let Some(who) = session(&server, &mut inner, &headers) else {
        return to_login();
    };
    let taken = crate::alerts::take(&mut inner, id, None, &who.name);
    server.persist_quietly(&mut inner).await;
    match taken {
        Ok(_) => Redirect::to("/alerts").into_response(),
        Err(crate::Refusal(StatusCode::NOT_FOUND, _)) => not_found("No such alert"),
        Err(refusal) => refused(refusal, "/alerts"),
    }
}

/// The releases, the latest first.
pub(crate) async fn releases(State(server): State<Shared>, headers: HeaderMap) -> Response {
    let mut inner = server.inner.lock().await;
    if !signed_in(&server, &mut inner, &headers) {
        return to_login();
    }
    let mut body = String::from(
        "<h1>Releases</h1><p class=\"sub\">Versions made from pipelines: notes, checksums, provenance.</p>",
    );
    if inner.releases.is_empty() {
        body.push_str("<p class=\"empty\">No release yet: <code>runix release create --pipeline ID --version 1.0.0 --server …</code></p>");
    } else {
        body.push_str("<ul class=\"list\">");
        for r in inner.releases.iter().rev() {
            let _ = write!(
                body,
                "<li><a class=\"card\" href=\"/releases/{}\"><div class=\"row\"><span class=\"name\">{}</span>",
                esc(&runix_runner::protocol::encode(&r.version)),
                esc(&r.version)
            );
            badge(&mut body, release_badge(r));
            let _ = write!(
                body,
                "</div><p class=\"meta\">pipeline #{} · commit {} · {}</p></a></li>",
                r.provenance.pipeline,
                esc(short(&r.provenance.commit)),
                plural(r.assets.len(), "file")
            );
        }
        body.push_str("</ul>");
    }
    page(StatusCode::OK, "Releases", false, true, &body)
}

/// A release: its notes, its files with their checksums, its provenance.
pub(crate) async fn release(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(version): Path<String>,
) -> Response {
    let mut inner = server.inner.lock().await;
    if !signed_in(&server, &mut inner, &headers) {
        return to_login();
    }
    let Some(r) = inner
        .releases
        .iter()
        .find(|r| r.version == version)
        .cloned()
    else {
        return not_found("No such release");
    };
    let encoded = runix_runner::protocol::encode(&r.version);
    let mut body = format!(
        "<a class=\"back\" href=\"/releases\">← Releases</a><div class=\"row\"><h1>{}</h1>",
        esc(&r.version)
    );
    badge(&mut body, release_badge(&r));
    let p = &r.provenance;
    let _ = write!(
        body,
        "</div><p class=\"sub\">{} @ {}{}{} · <a href=\"/pipelines/{}\">pipeline #{}</a></p><pre class=\"log\">{}</pre>",
        esc(&p.repository),
        esc(short(&p.commit)),
        p.branch
            .as_deref()
            .map(|b| format!(" · {}", esc(b)))
            .unwrap_or_default(),
        p.tag
            .as_deref()
            .map(|t| format!(" · tag {}", esc(t)))
            .unwrap_or_default(),
        p.pipeline,
        p.pipeline,
        esc(&r.notes)
    );
    if !r.simulated {
        use runix_runner::protocol::ReleaseState;
        let (action, label) = if r.state == ReleaseState::Published {
            ("unpublish", "Unpublish")
        } else {
            ("publish", "Publish")
        };
        let _ = write!(
            body,
            "<form class=\"actions\" method=\"post\" action=\"/releases/{encoded}/{action}\"><button>{label}</button></form>"
        );
    }
    if crate::assistant::may(&server, crate::AssistantAbout::Releases) {
        ask_assistant(
            &mut body,
            &format!("/releases/{}/summary", esc(&encoded)),
            "Sum up with the assistant",
            "Sends its notes, the names of its files and its known vulnerabilities to the model of the server.",
        );
    }
    let _ = write!(
        body,
        "<h2>Files · <a href=\"/releases/{encoded}/SHA256SUMS\">SHA256SUMS</a></h2>"
    );
    if r.assets.is_empty() {
        body.push_str("<p class=\"empty\">No artifact in this pipeline.</p>");
    } else {
        body.push_str("<ul class=\"list\"><li class=\"card\"><ul class=\"files\">");
        for a in &r.assets {
            // A file attached to the draft is in the registry of the releases only.
            let href = if a.attached.is_some() {
                format!("/registry/releases/{}/{}", r.version, a.name())
            } else {
                runix_runner::protocol::artifact_file(
                    runix_runner::protocol::Task {
                        pipeline: p.pipeline,
                        job: a.job,
                    },
                    &a.artifact,
                    &a.path,
                )
                .replacen("/api/v1", "", 1)
            };
            let _ = write!(
                body,
                "<li><a href=\"{}\" download>{}/{}</a> <span class=\"meta\">{} · sha256 {}</span></li>",
                esc(&href),
                esc(&a.artifact),
                esc(&a.path),
                size(a.size),
                esc(&a.sha256)
            );
        }
        body.push_str("</ul></li></ul>");
    }
    body.push_str(&dependencies(&r));
    body.push_str("<h2>Provenance</h2>");
    // Its files are served only when the workflow is that of the commit.
    if let Some(origin) = r.attested.as_ref().and_then(|a| a.statement()) {
        let origin = origin.origin();
        let _ = if origin == runix_provenance::Origin::Commit {
            write!(
                body,
                "<p class=\"sub\">Signed: {}. <a href=\"/registry/releases/{}/{file}\">{file}</a></p>",
                origin.says(),
                esc(&r.version),
                file = crate::provenance::FILES[1],
            )
        } else {
            write!(
                body,
                "<p class=\"sub\">Not given beside the files: {}.</p>",
                origin.says()
            )
        };
    }
    body.push_str("<ul class=\"list\">");
    for job in &p.jobs {
        let _ = write!(
            body,
            "<li class=\"card\"><div class=\"row\"><span class=\"name\">{}</span><span class=\"meta\">{}</span></div>",
            esc(&job.id),
            esc(&job.result)
        );
        if let Some(agent) = &job.agent {
            let system = job
                .tools
                .iter()
                .find(|t| t.name == "system")
                .map(|t| t.version.clone())
                .unwrap_or_default();
            let _ = write!(
                body,
                "<p class=\"meta\">on {} · {}</p>",
                esc(agent),
                esc(&system)
            );
        }
        body.push_str("</li>");
    }
    body.push_str("</ul>");
    page(StatusCode::OK, &r.version, false, true, &body)
}

/// What the second build of a `reproducible:` job gave.
fn built_again(rebuilt: Option<&runix_runner::protocol::Rebuilt>) -> String {
    let Some(r) = rebuilt else {
        return String::new();
    };
    let mut out = String::from("<h2>Built twice</h2><div class=\"card\"><div class=\"row\">");
    let _ = write!(
        out,
        "<span class=\"name\"><a href=\"/pipelines/{0}\">#{0}</a>{1}</span>",
        r.pipeline,
        r.agent
            .as_ref()
            .map_or(String::new(), |a| format!(" on {}", esc(a)))
    );
    badge(&mut out, crate::rebuild::word(r.verdict));
    out.push_str("</div><p class=\"meta\">Built a second time from nothing at the same commit, and its files compared. This server vouches for both builds: it is no second opinion from someone else.</p></div>");
    out
}

/// The toolchains and the images a job was given, as its agent says them.
fn built_with(job: &crate::Job) -> String {
    if job.toolchains.is_empty() && job.images.is_empty() {
        return String::new();
    }
    let mut out = String::from("<h2>Built with</h2><ul class=\"files\">");
    let mut line = |name: String, digest: Option<&str>, locked: bool| {
        let digest = digest.map_or(String::new(), |d| {
            format!(" · sha256 {}", d.strip_prefix("sha256:").unwrap_or(d))
        });
        let _ = write!(
            out,
            "<li><span class=\"name\">{}</span> <span class=\"meta\">{}{}</span></li>",
            esc(&name),
            if locked { "locked" } else { "of that day" },
            esc(&digest)
        );
    };
    for t in &job.toolchains {
        let version = match &t.build {
            Some(build) => format!("{} {}+{build}", t.language, t.version),
            None => format!("{} {}", t.language, t.version),
        };
        line(version, t.sha256.as_deref(), t.locked);
    }
    for i in &job.images {
        line(i.name.clone(), i.digest.as_deref(), i.locked);
    }
    out.push_str("</ul>");
    out
}

/// What a release depends on, and what is known of it now.
fn dependencies(r: &runix_runner::protocol::Release) -> String {
    let mut out = String::new();
    if r.dependencies.is_none() && r.checked.is_none() {
        return out;
    }
    out.push_str("<h2>Dependencies</h2>");
    let mut line = |text: &str| {
        let _ = write!(out, "<p class=\"sub\">{}</p>", esc(text));
    };
    if let Some(d) = &r.dependencies {
        match &d.failed {
            Some(why) => line(&format!("Not read: {why}.")),
            None if d.read.is_empty() && d.unread.is_empty() => line("No lockfile in its commit."),
            None if d.read.is_empty() => {}
            None => line(&format!(
                "{} locked by its commit in {}{}.",
                plural(d.packages, "package"),
                d.read.join(", "),
                match d.unpinned {
                    0 => String::new(),
                    n => format!(", {n} without a checksum"),
                }
            )),
        }
        if !d.unread.is_empty() {
            line(&format!("Not read: {}.", d.unread.join(", ")));
        }
        if let Some(n) = d.not_in_sbom.filter(|n| *n > 0) {
            line(&format!("Not in its SBOM: {}.", plural(n, "package")));
        }
    }
    if let Some(checked) = &r.checked {
        let hours = crate::retention::now().saturating_sub(checked.at) / 3600;
        line(&format!(
            "Checked against OSV {}: {}.{}",
            match hours {
                0 => "less than an hour ago".to_owned(),
                h if h < 48 => format!("{} ago", plural(h as usize, "hour")),
                h => format!("{} days ago", h / 24),
            },
            match checked.findings.len() {
                0 => "nothing known".to_owned(),
                n => plural(n, "finding"),
            },
            if hours < 48 {
                ""
            } else {
                " It is old: more may be known since."
            }
        ));
        if !checked.findings.is_empty() {
            out.push_str("<ul class=\"list\">");
            for f in &checked.findings {
                let bad = f.malicious || matches!(&*f.severity, "critical" | "high");
                let kind = if f.malicious {
                    "malicious"
                } else {
                    &f.severity
                };
                let _ = write!(out, "<li class=\"card\"><div class=\"row\">");
                badge(&mut out, (if bad { "bad" } else { "warn" }, kind));
                let _ = write!(
                    out,
                    "<span class=\"name\">{}</span></div><p class=\"meta\">{}{}</p></li>",
                    esc(&f.package),
                    esc(&f.ids.join(" ")),
                    if f.fixed.is_empty() {
                        String::new()
                    } else {
                        format!(" · fixed in {}", esc(&f.fixed.join(", ")))
                    }
                );
            }
            out.push_str("</ul>");
        }
    }
    out
}

/// The checksums of a release, for a signed-in person.
pub(crate) async fn release_sums(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(version): Path<String>,
) -> Response {
    let mut inner = server.inner.lock().await;
    if !signed_in(&server, &mut inner, &headers) {
        return to_login();
    }
    match inner.releases.iter().find(|r| r.version == version) {
        Some(r) => (
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            r.sha256sums(),
        )
            .into_response(),
        None => not_found("No such release"),
    }
}

/// Publishes or unpublishes a release, for a signed-in person.
pub(crate) async fn release_change(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((version, action)): Path<(String, String)>,
) -> Response {
    if !signed_in(&server, &mut *server.inner.lock().await, &headers) {
        return to_login();
    }
    let publish = match action.as_str() {
        "publish" => true,
        "unpublish" => false,
        _ => return not_found("No such action"),
    };
    match crate::releases::change(&server, &version, publish).await {
        Ok(_) => Redirect::to(&format!(
            "/releases/{}",
            runix_runner::protocol::encode(&version)
        ))
        .into_response(),
        Err(refusal) => refused(refusal, "/releases"),
    }
}

/// The environments, the version each runs, and their journal.
pub(crate) async fn environments(State(server): State<Shared>, headers: HeaderMap) -> Response {
    use runix_deploy::{DeploymentState as S, Kind};
    let mut inner = server.inner.lock().await;
    let Some(who) = session(&server, &mut inner, &headers) else {
        return to_login();
    };
    let deploys = who.role.can(runix_auth::Permission::Deploy);
    let approves = who.role.can(runix_auth::Permission::Approve);
    let mut body = String::from(
        "<h1>Deployments</h1><p class=\"sub\">Environments, the version each runs, and their journal.</p>",
    );
    if inner.environments.is_empty() {
        body.push_str("<p class=\"empty\">No environment yet: <code>runix env set production --deploy … --server …</code></p>");
    }
    for env in &inner.environments {
        let _ = write!(
            body,
            "<h2>{}</h2><div class=\"card\"><div class=\"row\"><span class=\"name\">{}</span>",
            esc(&env.name),
            esc(env.active.as_deref().unwrap_or("nothing deployed"))
        );
        badge(&mut body, ("reuse", env.strategy.name()));
        if env.locked {
            badge(&mut body, ("wait", "locked"));
        }
        let _ = write!(
            body,
            "</div><p class=\"meta\">{} instance{} on {}{}{}{}{}{}</p><ul class=\"files\">",
            env.instances,
            if env.instances == 1 { "" } else { "s" },
            esc(&env.runner),
            env.docker
                .as_ref()
                .map(|d| format!(" · Docker containers of {}", esc(&d.image)))
                .unwrap_or_default(),
            match (&env.ssh, &env.kubernetes) {
                (Some(s), _) => format!(" · through ssh on {}", esc(&s.hosts.join(", "))),
                (None, Some(k)) => format!(
                    " · Kubernetes, deployment/{} in {}",
                    esc(&k.deployment),
                    esc(k.namespace.as_deref().unwrap_or("default"))
                ),
                (None, None) => String::new(),
            } + &env
                .service
                .as_ref()
                .map(|s| format!(" · the service {}", esc(&s.unit)))
                .unwrap_or_default(),
            match (&env.verify, &env.files) {
                (Some(_), Some(_)) => " · the files of the release · verified first",
                (Some(_), None) => " · verified first",
                (None, Some(_)) => " · the files of the release",
                (None, None) => "",
            },
            if env.approval { " · approval" } else { "" },
            if env.auto_rollback {
                " · rolls back by itself"
            } else {
                ""
            }
        );
        for d in inner
            .deployments
            .iter()
            .rev()
            .filter(|d| d.environment == env.name)
            .take(10)
        {
            let (class, word) = match d.state {
                S::Succeeded => ("ok", "succeeded"),
                S::Failed => ("bad", "failed"),
                S::Running => ("run", "running"),
                S::WaitingApproval => ("wait", "waiting for approval"),
                S::Cancelled => ("off", "cancelled"),
            };
            let _ = write!(
                body,
                "<li><span class=\"name\">#{} {}{} → {}</span> ",
                d.id,
                match (d.kind, d.pull_request) {
                    (Kind::Rollback, _) => "rollback ".to_owned(),
                    (Kind::Preview, Some(n)) => format!("preview of #{n} "),
                    (Kind::Teardown, Some(n)) => format!("teardown of #{n} "),
                    _ => String::new(),
                },
                esc(d.from.as_deref().unwrap_or("nothing")),
                esc(&d.version)
            );
            badge(&mut body, (class, word));
            if let Some(p) = d.pipeline {
                let _ = write!(body, " <a href=\"/pipelines/{p}\">pipeline #{p}</a>");
            }
            if let Some(reason) = &d.reason {
                let _ = write!(body, "<p class=\"why\">{}</p>", esc(reason));
            }
            if d.state == S::WaitingApproval && approves {
                let _ = write!(
                    body,
                    "<form class=\"row\" method=\"post\" action=\"/deployments/{0}/approve\"><button>Approve</button><button class=\"quiet\" formaction=\"/deployments/{0}/cancel\">Cancel</button></form>",
                    d.id
                );
            }
            body.push_str("</li>");
        }
        body.push_str("</ul>");
        let incidents = inner.incidents.iter().rev();
        for i in incidents.filter(|i| i.is_open() && i.environment == env.name) {
            let _ = write!(
                body,
                "<p class=\"row\"><a href=\"/incidents/{0}\">Incident #{0}</a> ",
                i.id
            );
            badge(&mut body, incident_badge(i.state));
            body.push_str("</p>");
        }
        if deploys {
            commands(&mut body, &inner, env);
        }
        body.push_str("</div>");
    }
    page(
        StatusCode::OK,
        "Deployments",
        inner.deployments.iter().any(|d| d.state == S::Running),
        true,
        &body,
    )
}

fn incident_badge(state: runix_deploy::IncidentState) -> (&'static str, &'static str) {
    use runix_deploy::IncidentState as S;
    let class = match state {
        S::Open => "bad",
        S::Acknowledged => "wait",
        S::Resolved => "ok",
    };
    (class, state.name())
}

/// An incident: what happened, and who is on it.
pub(crate) async fn incident(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    use runix_deploy::IncidentState as S;
    let mut inner = server.inner.lock().await;
    let Some(who) = session(&server, &mut inner, &headers) else {
        return to_login();
    };
    let Some(i) = inner.incidents.iter().find(|i| i.id == id) else {
        return not_found("No such incident");
    };
    let mut body = format!(
        "<a class=\"back\" href=\"/environments\">← Deployments</a><div class=\"row\"><h1>Incident #{id}</h1>"
    );
    badge(&mut body, incident_badge(i.state));
    let _ = write!(
        body,
        "</div><p class=\"sub\">On {}: {} did not go{}.</p><ul class=\"list\">",
        esc(&i.environment),
        esc(&i.version),
        (i.from.as_ref()).map_or(String::new(), |from| format!(", in place of {}", esc(from)))
    );
    for e in &i.timeline {
        let _ = write!(
            body,
            "<li class=\"card\"><p>{}</p><p class=\"meta\">{}{}</p></li>",
            esc(&e.what),
            esc(&crate::guard::iso8601(e.at)),
            (e.by.as_ref()).map_or(String::new(), |by| format!(" · {}", esc(by)))
        );
    }
    body.push_str("</ul>");
    if i.is_open() && who.role.can(runix_auth::Permission::Deploy) {
        let _ = write!(
            body,
            "<form class=\"fields\" method=\"post\" action=\"/incidents/{id}/resolve\"><label>A note, if any<input name=\"note\" maxlength=\"500\" autocomplete=\"off\"></label><div class=\"row\"><button>Resolved</button>{}</div></form>",
            if i.state == S::Open {
                format!(
                    "<button class=\"quiet\" formaction=\"/incidents/{id}/acknowledge\">I am on it</button>"
                )
            } else {
                String::new()
            }
        );
    }
    page(StatusCode::OK, "Incident", false, true, &body)
}

/// The person signed in is on an incident, or resolves it.
pub(crate) async fn incident_settle(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((id, action)): Path<(u64, String)>,
    Form(said): Form<runix_deploy::IncidentNote>,
) -> Response {
    let mut inner = server.inner.lock().await;
    let Some(who) = session(&server, &mut inner, &headers) else {
        return to_login();
    };
    let resolve = match action.as_str() {
        "acknowledge" => false,
        "resolve" => true,
        _ => return not_found("No such action"),
    };
    let settled = crate::deploys::settle(&mut inner, id, resolve, said.note, &who.name);
    server.persist(&mut inner).await;
    let back = format!("/incidents/{id}");
    match settled {
        Ok(_) => Redirect::to(&back).into_response(),
        Err(crate::Refusal(StatusCode::NOT_FOUND, _)) => not_found("No such incident"),
        Err(refusal) => refused(refusal, &back),
    }
}

/// What is asked of an environment: the form of its page.
fn commands(body: &mut String, inner: &Inner, env: &runix_deploy::Environment) {
    let at = runix_runner::protocol::encode(&env.name);
    match crate::deploys::offers(inner, env) {
        Ok(versions) => {
            let _ = write!(
                body,
                "<form class=\"actions\" action=\"/environments/{at}/deploy\"><label>Version<select name=\"version\">"
            );
            let there = |v: &&String| env.active.as_ref() == Some(*v);
            // The newest that is not there.
            let first = versions.iter().find(|v| !there(v));
            for version in versions.iter().take(LISTED) {
                let _ = write!(
                    body,
                    "<option value=\"{0}\"{1}>{0}{2}</option>",
                    esc(version),
                    if first == Some(version) {
                        " selected"
                    } else {
                        ""
                    },
                    if there(&version) { " (there now)" } else { "" }
                );
            }
            body.push_str("</select></label><button>Deploy…</button></form>");
        }
        Err(why) => {
            let _ = write!(
                body,
                "<p class=\"meta\">Nothing to deploy now: {}.</p>",
                esc(&why)
            );
        }
    }
    if env.active.is_some() {
        sure(body, "Roll back", &format!("/environments/{at}/rollback"));
    }
    let (action, label) = if env.locked {
        ("unlock", "Unlock")
    } else {
        ("lock", "Lock: no deployment")
    };
    let _ = write!(
        body,
        "<form class=\"actions\" method=\"post\" action=\"/environments/{at}/{action}\"><button class=\"quiet\">{label}</button></form>"
    );
}

/// A command that a finger could touch by mistake: asked once more, on a page of its own,
/// which does not reload while one reads it.
fn sure(body: &mut String, label: &str, at: &str) {
    let _ = write!(
        body,
        "<p class=\"actions\"><a class=\"quiet button\" href=\"{}\">{}…</a></p>",
        esc(at),
        esc(label)
    );
}

/// That page: what is done once `label` is touched, by a form sent `to` with `given`.
fn are_you(what: &str, then: &str, label: &str, to: &str, given: &str, back: &str) -> Response {
    let body = format!(
        "<h1>{}</h1><p class=\"sub\">{}</p><form class=\"actions\" method=\"post\" action=\"{}\">{given}<button>{}</button></form><p class=\"actions\"><a class=\"quiet button\" href=\"{}\">No, back</a></p>",
        esc(what),
        esc(then),
        esc(to),
        esc(label),
        esc(back)
    );
    page(StatusCode::OK, label, false, true, &body)
}

/// Asks once more before a deployment.
pub(crate) async fn environment_deploy_sure(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Query(asked): Query<DeployRequest>,
) -> Response {
    let mut inner = server.inner.lock().await;
    if !signed_in(&server, &mut inner, &headers) {
        return to_login();
    }
    let Some(env) = inner.environments.iter().find(|e| e.name == name) else {
        return not_found("No such environment");
    };
    let version = esc(&asked.version);
    are_you(
        &format!("Deploy {} to {name}?", asked.version),
        &format!(
            "{} is there now. {}",
            env.active.as_deref().unwrap_or("Nothing"),
            if env.approval {
                "It waits for an approval first."
            } else {
                "It starts at once."
            }
        ),
        "Deploy",
        &format!(
            "/environments/{}/deploy",
            runix_runner::protocol::encode(&name)
        ),
        &format!("<input type=\"hidden\" name=\"version\" value=\"{version}\">"),
        "/environments",
    )
}

/// Asks once more before a rollback, and says to what.
pub(crate) async fn environment_turn_sure(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((name, action)): Path<(String, String)>,
) -> Response {
    let mut inner = server.inner.lock().await;
    if !signed_in(&server, &mut inner, &headers) {
        return to_login();
    }
    if action != "rollback" {
        return not_found("No such page");
    }
    match crate::deploys::before(&inner, &name) {
        Ok((env, version)) => are_you(
            &format!("Roll {name} back to {version}?"),
            &format!(
                "{} is there now. It starts at once.",
                env.active.as_deref().unwrap_or("Nothing")
            ),
            "Roll back",
            &format!(
                "/environments/{}/rollback",
                runix_runner::protocol::encode(&name)
            ),
            "",
            "/environments",
        ),
        Err(refusal) => refused(refusal, "/environments"),
    }
}

/// Asks once more before a pipeline is cancelled.
pub(crate) async fn pipeline_cancel_sure(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    let mut inner = server.inner.lock().await;
    if !signed_in(&server, &mut inner, &headers) {
        return to_login();
    }
    let Some(p) = inner.pipeline(id) else {
        return no_pipeline(&inner, id);
    };
    are_you(
        &format!("Cancel pipeline #{id} {}?", p.plan.name),
        "The jobs that run are stopped, the others never start.",
        "Cancel this pipeline",
        &format!("/pipelines/{id}/cancel"),
        "",
        &format!("/pipelines/{id}"),
    )
}

/// And one of its jobs.
pub(crate) async fn job_cancel_sure(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((id, index)): Path<(u64, usize)>,
) -> Response {
    let mut inner = server.inner.lock().await;
    if !signed_in(&server, &mut inner, &headers) {
        return to_login();
    }
    let Some(p) = inner.pipeline(id) else {
        return no_pipeline(&inner, id);
    };
    let Some(job) = p.plan.jobs.get(index) else {
        return not_found("No such job");
    };
    are_you(
        &format!("Cancel {} of #{id} {}?", job.id, p.plan.name),
        "It is stopped, or never starts; neither do the jobs that need it.",
        "Cancel this job",
        &format!("/pipelines/{id}/jobs/{index}/cancel"),
        "",
        &format!("/pipelines/{id}/jobs/{index}"),
    )
}

/// Deploys a version there, for a signed-in person allowed to.
pub(crate) async fn environment_deploy(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Form(asked): Form<DeployRequest>,
) -> Response {
    let mut inner = server.inner.lock().await;
    if !signed_in(&server, &mut inner, &headers) {
        return to_login();
    }
    let result = crate::deploys::deploy(&mut inner, &name, &asked.version);
    server.persist(&mut inner).await;
    match result {
        Ok(_) => Redirect::to("/environments").into_response(),
        Err(refusal) => refused(refusal, "/environments"),
    }
}

/// Rolls it back, locks it or unlocks it.
pub(crate) async fn environment_turn(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((name, action)): Path<(String, String)>,
) -> Response {
    let mut inner = server.inner.lock().await;
    if !signed_in(&server, &mut inner, &headers) {
        return to_login();
    }
    let result = match action.as_str() {
        "rollback" => crate::deploys::rollback(&mut inner, &name).map(|_| ()),
        "lock" | "unlock" => crate::deploys::lock(&mut inner, &name, action == "lock").map(|_| ()),
        _ => return not_found("No such action"),
    };
    server.persist(&mut inner).await;
    match result {
        Ok(()) => Redirect::to("/environments").into_response(),
        Err(refusal) => refused(refusal, "/environments"),
    }
}

/// Approves or cancels a deployment, for a signed-in person.
pub(crate) async fn deployment_decide(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((id, action)): Path<(u64, String)>,
) -> Response {
    let mut inner = server.inner.lock().await;
    if !signed_in(&server, &mut inner, &headers) {
        return to_login();
    }
    let approve = match action.as_str() {
        "approve" => true,
        "cancel" => false,
        _ => return not_found("No such action"),
    };
    let result = crate::deploys::decide(&mut inner, id, approve);
    server.persist(&mut inner).await;
    match result {
        Ok(_) => Redirect::to("/environments").into_response(),
        Err(refusal) => refused(refusal, "/environments"),
    }
}

fn secs(d: std::time::Duration) -> String {
    format!("{:.2}s", d.as_secs_f64())
}

/// What the analysis of the code of a job found: how many of each severity, then the most
/// serious, each with its place.
fn analysis(body: &mut String, found: &runix_tests::sarif::Findings) {
    use runix_tests::sarif::Severity;
    const SHOWN: usize = 100;
    let class = |severity| match severity {
        Severity::Critical | Severity::High => "bad",
        Severity::Medium => "wait",
        Severity::Low => "off",
    };
    let tools: Vec<&str> = found.tools.iter().map(String::as_str).collect();
    let _ = write!(
        body,
        "<h2>Analysis of the code</h2><div class=\"card\"><div class=\"row\"><span class=\"name\">{}</span>",
        esc(&tools.join(", "))
    );
    if found.total() == 0 {
        badge(body, ("ok", "no finding"));
    }
    for severity in Severity::ALL {
        let n = found.counts.get(&severity).copied().unwrap_or(0);
        if n > 0 {
            badge(body, (class(severity), &format!("{n} {}", severity.name())));
        }
    }
    if found.accepted > 0 {
        badge(body, ("off", &format!("{} accepted", found.accepted)));
    }
    body.push_str("</div><ul class=\"files\">");
    for finding in found.list.iter().take(SHOWN) {
        let _ = write!(
            body,
            "<li><div class=\"row\"><span class=\"name\">{}</span>",
            esc(&finding.place().unwrap_or_else(|| finding.rule.clone()))
        );
        badge(body, (class(finding.severity), finding.severity.name()));
        let _ = write!(
            body,
            "</div><p class=\"why\">{} ({})</p></li>",
            esc(&finding.message),
            esc(&finding.rule)
        );
    }
    body.push_str("</ul>");
    let more = found.total() - found.list.len().min(SHOWN) as u64;
    if more > 0 {
        let _ = write!(body, "<p class=\"meta\">And {more} more.</p>");
    }
    body.push_str("</div>");
}

/// What a job measured, beside what each measure usually is: the worst first, then those
/// nothing says that of.
fn measured(body: &mut String, measures: &runix_tests::measures::Measures) {
    use runix_tests::measures::NOTABLE;
    const SHOWN: usize = 100;
    let tools: Vec<&str> = measures.tools.iter().map(String::as_str).collect();
    let _ = write!(
        body,
        "<h2><a href=\"/measures\">Measures</a></h2><div class=\"card\"><div class=\"row\"><span class=\"name\">{}</span></div><p class=\"meta\">{}</p><ul class=\"files\">",
        esc(&tools.join(", ")),
        esc(&measures.summary())
    );
    let new = (measures.list.iter())
        .filter(|m| m.before.is_none())
        .map(|m| (m, 0.0));
    for (measure, worse) in measures.worst().into_iter().chain(new).take(SHOWN) {
        let _ = write!(
            body,
            "<li><div class=\"row\"><span class=\"name\">{}</span>",
            esc(&measure.name)
        );
        if worse >= NOTABLE {
            badge(body, ("bad", "worse"));
        } else if worse <= -NOTABLE {
            badge(body, ("ok", "better"));
        }
        let _ = write!(
            body,
            "</div><p class=\"why\">{}</p></li>",
            esc(&measure.compared())
        );
    }
    body.push_str("</ul>");
    let more = measures.list.len().saturating_sub(SHOWN) as u64 + measures.left_out;
    if more > 0 {
        let _ = write!(body, "<p class=\"meta\">And {more} more.</p>");
    }
    body.push_str("</div>");
}

/// The lines its tests ran, then the files where they missed the most, and which.
fn covered(body: &mut String, coverage: &runix_tests::coverage::Coverage) {
    const SHOWN: usize = 20;
    if coverage.lines == 0 {
        return;
    }
    let _ = write!(
        body,
        "<h2>Coverage</h2><div class=\"card\"><div class=\"row\"><span class=\"name\">{:.1}% of the lines ({} of {})</span></div><ul class=\"files\">",
        coverage.percent(),
        coverage.covered,
        coverage.lines
    );
    let mut missed = coverage.told().files;
    missed.retain(|f| f.covered < f.lines);
    for file in missed.iter().take(SHOWN) {
        let _ = write!(
            body,
            "<li><span class=\"name\">{}</span><p class=\"meta\">{}</p></li>",
            esc(&file.path),
            file.says()
        );
    }
    body.push_str("</ul>");
    if missed.len() > SHOWN {
        let _ = write!(
            body,
            "<p class=\"meta\">and {} more</p>",
            plural(missed.len() - SHOWN, "file")
        );
    }
    body.push_str("</div>");
}

/// The most that a list which can be of tens of thousands (the files of an artifact, the
/// tests that failed) shows: a browser is slow with all of them.
const LISTED: usize = 500;

/// Said at the end of a list of `all` things cut to [`LISTED`].
fn more(body: &mut String, all: usize) {
    if all > LISTED {
        let _ = write!(body, "<li class=\"meta\">and {} more</li>", all - LISTED);
    }
}

/// Those of these tests that failed, and why.
fn failures<'a>(body: &mut String, tests: impl IntoIterator<Item = &'a runix_tests::TestCase>) {
    let mut all = 0;
    let tests = tests.into_iter();
    for case in tests.filter(|t| t.outcome == runix_tests::Outcome::Failed) {
        all += 1;
        if all > LISTED {
            continue;
        }
        let _ = write!(body, "<li><span class=\"name\">{}</span>", esc(&case.key()));
        if let Some(m) = &case.message {
            let _ = write!(body, "<p class=\"why\">{}</p>", esc(m));
        }
        body.push_str("</li>");
    }
    more(body, all);
}

/// What the tests of a job let through: the share of the mutants they noticed, then those
/// they did not, each with its place.
fn unnoticed(body: &mut String, mutants: &runix_tests::mutants::Mutants) {
    const SHOWN: usize = 100;
    let tools: Vec<&str> = mutants.tools.iter().map(String::as_str).collect();
    let _ = write!(
        body,
        "<h2>Mutants</h2><div class=\"card\"><div class=\"row\"><span class=\"name\">{}</span>",
        esc(&tools.join(", "))
    );
    badge(body, ("ok", &format!("{} noticed", mutants.killed)));
    if mutants.survived > 0 {
        badge(body, ("wait", &format!("{} not noticed", mutants.survived)));
    }
    let _ = write!(
        body,
        "</div><p class=\"meta\">{}</p><ul class=\"files\">",
        esc(&mutants.summary())
    );
    for survivor in mutants.list.iter().take(SHOWN) {
        let _ = write!(
            body,
            "<li><div class=\"row\"><span class=\"name\">{}</span>",
            esc(&survivor.place())
        );
        if survivor.unseen {
            badge(body, ("off", "no test runs it"));
        }
        let _ = write!(
            body,
            "</div><p class=\"why\">{}</p></li>",
            esc(&survivor.change)
        );
    }
    body.push_str("</ul>");
    let more = mutants.survived - mutants.list.len().min(SHOWN) as u64;
    if more > 0 {
        let _ = write!(body, "<p class=\"meta\">And {more} more.</p>");
    }
    body.push_str("</div>");
}

/// The memory of the tests: failed, slowest, flaky, slower than before.
pub(crate) async fn tests(
    State(server): State<Shared>,
    headers: HeaderMap,
    axum::extract::Query(filter): axum::extract::Query<crate::tests::Filter>,
) -> Response {
    if !signed_in(&server, &mut *server.inner.lock().await, &headers) {
        return to_login();
    }
    let report = crate::tests::report(&server, &filter, 8).await;
    let value = |v: &Option<String>| esc(v.as_deref().unwrap_or(""));
    let mut body = format!(
        "<h1>Tests</h1><p class=\"sub\">The memory of the tests of the pipelines: flaky tests passed and failed on the same commit. <a href=\"/measures\">What the jobs measured</a></p><form class=\"filters\" method=\"get\" action=\"/tests\"><label>Branch<input name=\"branch\" value=\"{}\"></label><label>Runner<input name=\"runner\" value=\"{}\"></label><label>Platform<input name=\"platform\" value=\"{}\"></label><button>Filter</button></form>",
        value(&filter.branch),
        value(&filter.runner),
        value(&filter.platform)
    );
    let Some(run) = report.run else {
        body.push_str(
            "<p class=\"empty\">No test report yet: add a <code>tests:</code> step to a job.</p>",
        );
        return page(StatusCode::OK, "Tests", false, true, &body);
    };
    let s = report.summary;
    let _ = write!(
        body,
        "<h2>Latest · <a href=\"/pipelines/{run}\">#{run}</a></h2><div class=\"card\"><div class=\"row\"><span class=\"name\">{}</span>",
        plural((s.passed + s.failed + s.skipped) as usize, "test")
    );
    badge(&mut body, ("ok", &format!("{} passed", s.passed)));
    if s.failed > 0 {
        badge(&mut body, ("bad", &format!("{} failed", s.failed)));
    }
    if s.skipped > 0 {
        badge(&mut body, ("off", &format!("{} skipped", s.skipped)));
    }
    body.push_str("</div><ul class=\"files\">");
    failures(&mut body, &report.failed);
    body.push_str("</ul></div>");
    if let Some(c) = &report.coverage {
        let _ = write!(
            body,
            "<h2>Coverage · <a href=\"/pipelines/{0}\">#{0}</a></h2><div class=\"card\"><div class=\"row\"><span class=\"name\">{1:.1}% of the lines ({2} of {3})</span>",
            c.run, c.percent, c.covered, c.lines
        );
        match (c.before, c.dropped) {
            (Some((before, _)), Some(points)) => badge(
                &mut body,
                ("bad", &format!("down {points:.1} points since #{before}")),
            ),
            (Some((before, _)), None) => {
                badge(&mut body, ("ok", &format!("no drop since #{before}")))
            }
            (None, _) => {}
        }
        body.push_str("</div><ul class=\"files\">");
        for (path, was, is) in &c.files {
            let _ = write!(
                body,
                "<li><span class=\"name\">{}</span><p class=\"why\">{was:.1}% → {is:.1}%</p></li>",
                esc(path)
            );
        }
        body.push_str("</ul></div>");
    }
    let tenths = |d: std::time::Duration| format!("{:.1}s", d.as_secs_f64());
    if !report.first.is_empty() {
        body.push_str("<h2>Run first</h2><p class=\"meta\">The tests most likely to reveal a regression: those that failed lately, the latest weighing most, and the new ones; <code>runix tests --first</code> gives their names to a test runner.</p><ul class=\"list\">");
        for f in &report.first {
            let _ = write!(
                body,
                "<li class=\"card\"><div class=\"row\"><span class=\"name\">{}</span>",
                esc(&f.test)
            );
            if f.new {
                badge(&mut body, ("wait", "new"));
            } else {
                badge(&mut body, ("bad", &format!("failed {}×", f.failed.len())));
            }
            let runs = f
                .failed
                .iter()
                .map(|r| format!("<a href=\"/pipelines/{r}\">#{r}</a>"))
                .collect::<Vec<_>>()
                .join(", ");
            let _ = write!(
                body,
                "</div><p class=\"meta\">{}{}</p></li>",
                tenths(f.duration),
                if runs.is_empty() {
                    String::new()
                } else {
                    format!(" · failed in {runs}")
                }
            );
        }
        body.push_str("</ul>");
    }
    if !report.unneeded.is_empty() {
        body.push_str("<h2>Possibly useless</h2><p class=\"meta\">Tests that never run, or are reported twice: to look at, RUNIX removes nothing.</p><ul class=\"list\">");
        for u in report.unneeded.iter().take(LISTED) {
            let _ = write!(
                body,
                "<li class=\"card\"><div class=\"row\"><span class=\"name\">{}</span>",
                esc(&u.test)
            );
            badge(
                &mut body,
                match u.why {
                    runix_tests::Why::Skipped { .. } => ("off", "never runs"),
                    runix_tests::Why::Duplicate { .. } => ("wait", "duplicate"),
                },
            );
            let _ = write!(
                body,
                "</div><p class=\"meta\">{}</p></li>",
                esc(&u.why.to_string())
            );
        }
        more(&mut body, report.unneeded.len());
        body.push_str("</ul>");
    }
    if let Some(e) = &report.estimate {
        let _ = write!(
            body,
            "<h2>Duration · next run</h2><div class=\"card\"><div class=\"row\"><span class=\"name\">About {} for {}</span>",
            tenths(e.total),
            plural(e.tests, "test")
        );
        badge(
            &mut body,
            ("off", &format!("{} to {}", tenths(e.low), tenths(e.high))),
        );
        let _ = write!(
            body,
            "</div><p class=\"meta\">The tests of <a href=\"/pipelines/{0}\">#{0}</a>, each at its usual duration over the last {1} runs (from its fastest to its slowest){2}.</p></div>",
            e.run,
            e.runs,
            match e.new {
                0 => String::new(),
                n => format!(" · {n} new, timed once"),
            }
        );
    }
    if let Some(p) = &report.parallelism {
        let _ = write!(
            body,
            "<h2>Parallelism · <a href=\"/pipelines/{0}\">#{0}</a></h2><div class=\"card\"><div class=\"row\"><span class=\"name\">{1} tests, {2} in all</span>",
            p.run,
            p.tests,
            tenths(p.total)
        );
        if p.shards > 1 {
            badge(
                &mut body,
                (
                    "ok",
                    &format!(
                        "{} shards: {} at most",
                        p.shards,
                        tenths(p.split[0].duration)
                    ),
                ),
            );
        } else {
            badge(&mut body, ("off", "no split worth it"));
        }
        let options = p
            .options
            .iter()
            .map(|(n, d)| format!("{n}: {}", tenths(*d)))
            .collect::<Vec<_>>()
            .join(" · ");
        let _ = write!(
            body,
            "</div><p class=\"meta\">At their usual durations, the longest shard by number of shards: {} · the longest test takes {}.{}</p>",
            esc(&options),
            tenths(p.longest),
            if p.shards > 1 {
                format!(
                    " <code>parallel: {}</code> on their job, and a <code>split:</code> step, share them out.",
                    p.shards
                )
            } else {
                String::new()
            }
        );
        if p.shards > 1 {
            body.push_str("<ul class=\"files\">");
            for (i, shard) in p.split.iter().enumerate() {
                let _ = write!(
                    body,
                    "<li><span class=\"name\">Shard {} · {} · {}</span><p class=\"why\">{}</p></li>",
                    i + 1,
                    tenths(shard.duration),
                    shard.count(),
                    esc(&shard.brief(5))
                );
            }
            body.push_str("</ul>");
        }
        body.push_str("</div>");
    }
    let _ = write!(body, "<h2>Flaky · last {} runs</h2>", report.runs);
    if report.flaky.is_empty() {
        body.push_str("<p class=\"empty\">No flaky test.</p>");
    } else {
        body.push_str("<ul class=\"list\">");
        for f in &report.flaky {
            let runs = |list: &[u32]| {
                list.iter()
                    .map(|r| format!("<a href=\"/pipelines/{r}\">#{r}</a>"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let _ = write!(
                body,
                "<li class=\"card\"><div class=\"row\"><span class=\"name\">{}</span><span class=\"badge wait\">flaky</span></div><p class=\"meta\">commit {} · passed in {} · failed in {}</p></li>",
                esc(&f.test),
                esc(&f.commit[..f.commit.len().min(10)]),
                runs(&f.passed_in),
                runs(&f.failed_in)
            );
        }
        body.push_str("</ul>");
    }
    if !report.flakiness.is_empty() {
        body.push_str("<h2>Flaky over time</h2><ul class=\"list\">");
        for f in &report.flakiness {
            let (badge, since) = match f.passed_since {
                0 => ("bad", "failed last".to_owned()),
                n => ("wait", format!("passed {} since", plural(n, "run"))),
            };
            let _ = write!(
                body,
                "<li class=\"card\"><div class=\"row\"><span class=\"name\">{}</span><span class=\"badge {badge}\">{since}</span></div><p class=\"meta\">flaky on {} · failed in {} of {} · last failure <a href=\"/pipelines/{last}\">#{last}</a></p></li>",
                esc(&f.test),
                plural(f.commits.len(), "commit"),
                f.failures,
                plural(f.runs, "run"),
                last = f.last_failure,
            );
        }
        body.push_str("</ul>");
    }
    body.push_str("<h2>Slowest</h2><ul class=\"list\">");
    for case in &report.slowest {
        let _ = write!(
            body,
            "<li class=\"card\"><div class=\"row\"><span class=\"name\">{}</span><span class=\"meta\">{}</span></div></li>",
            esc(&case.key()),
            secs(case.duration)
        );
    }
    body.push_str("</ul>");
    if !report.regressions.is_empty() {
        body.push_str("<h2>Slower than before</h2><ul class=\"list\">");
        for r in &report.regressions {
            let _ = write!(
                body,
                "<li class=\"card\"><div class=\"row\"><span class=\"name\">{}</span><span class=\"badge warn\">{} → {}</span></div></li>",
                esc(&r.test),
                secs(r.before),
                secs(r.now)
            );
        }
        body.push_str("</ul>");
    }
    page(StatusCode::OK, "Tests", false, true, &body)
}

fn short(revision: &str) -> &str {
    &revision[..revision.len().min(10)]
}

/// One figure of the overview: its value and what it is.
fn stat(out: &mut String, class: &str, value: &str, what: &str) {
    let _ = write!(
        out,
        "<li><b class=\"{class}\">{}</b><span>{}</span></li>",
        esc(value),
        esc(what)
    );
}

/// CPU time read by people: `840 ms`, `12.4 s`, then as a duration.
fn cpu_time(ms: u64) -> String {
    match ms {
        0..1000 => format!("{ms} ms"),
        1000..60_000 => format!("{:.1} s", ms as f64 / 1000.0),
        _ => took(Duration::from_millis(ms)),
    }
}

/// What a pipeline runs for, after its commit.
fn runs_for(pull_request: Option<u64>, tag: Option<&str>, branch: Option<&str>) -> String {
    runix_runner::protocol::runs_for(pull_request, tag, branch)
        .map_or_else(String::new, |what| format!(" · {}", esc(&what)))
}

/// A duration read by people: `42s`, `3m 05s`, `1h 02m`.
pub(crate) fn took(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m {:02}s", s / 60, s % 60),
        _ => format!("{}h {:02}m", s / 3600, s % 3600 / 60),
    }
}

pub(crate) async fn home(State(server): State<Shared>, headers: HeaderMap) -> Response {
    // What is wrong now, by the rules of the alerts (they read the state themselves).
    let alerts = crate::alerts::now(&server).await;
    let mut inner = server.inner.lock().await;
    // A session of a token limited to some projects sees their pipelines only. Who it is
    // is asked once: the token may end while the page is made.
    let Some(who) = session(&server, &mut inner, &headers) else {
        return to_login();
    };
    inner.sweep(server.config.offline_after);
    inner.explain();
    server.persist_quietly(&mut inner).await;
    // Every one of them, but only how it ended: their whole is for those shown.
    let ours: Vec<(&crate::Pipeline, Option<Outcome>)> = inner
        .pipelines
        .iter()
        .rev()
        .filter(|p| who.covers(&p.source.repository))
        .map(|p| (p, crate::outcome(p)))
        .collect();
    // The agents belong to every project: not shown to a token limited to some.
    let everything = who.projects.is_empty();
    let mut body = String::from("<h1>Pipelines</h1>");
    let agents = inner.agents.len();
    if everything {
        let _ = write!(
            body,
            "<p class=\"sub\">{} submitted · {agents} agent{}</p>",
            ours.len(),
            if agents == 1 { "" } else { "s" }
        );
    } else {
        let _ = write!(body, "<p class=\"sub\">{} submitted</p>", ours.len());
    }
    if who.role.can(runix_auth::Permission::Run) {
        body.push_str("<p class=\"meta\"><a class=\"start\" href=\"/start\">Start a pipeline</a>");
        if crate::assistant::may(&server, crate::AssistantAbout::Workflows) {
            body.push_str(" · <a class=\"start\" href=\"/write\">Write a workflow</a>");
        }
        body.push_str("</p>");
    }
    // The overview: where the pipelines stand, how often they pass and how long they
    // take; for whoever sees everything, the machines, what is wrong and the latest
    // deployments too.
    let count = |o: Option<Outcome>| ours.iter().filter(|(_, had)| *had == o).count();
    let (running, passed, failed) = (
        count(None),
        count(Some(Outcome::Passed)),
        count(Some(Outcome::Failed)),
    );
    body.push_str("<h2>Overview</h2><ul class=\"stats\">");
    stat(&mut body, "run", &running.to_string(), "running");
    stat(&mut body, "bad", &failed.to_string(), "failed");
    stat(&mut body, "ok", &passed.to_string(), "passed");
    let rate = (passed * 100)
        .checked_div(passed + failed)
        .map_or_else(|| "–".to_owned(), |r| format!("{r}%"));
    stat(&mut body, "", &rate, "success rate (passed or failed)");
    let times: Vec<Duration> = ours
        .iter()
        .filter(|(_, o)| matches!(o, Some(Outcome::Passed | Outcome::Failed | Outcome::Hybrid)))
        .filter_map(|(p, _)| crate::observe::took_time(p))
        .collect();
    let mean = if times.is_empty() {
        "–".to_owned()
    } else {
        took(times.iter().sum::<Duration>() / times.len() as u32)
    };
    stat(&mut body, "", &mean, "mean time of a pipeline");
    if everything {
        let online = inner
            .agents
            .iter()
            .filter(|a| a.online && !a.on_pause())
            .count();
        let unavailable = inner.agents.len() - online;
        stat(&mut body, "ok", &online.to_string(), "agents online");
        stat(
            &mut body,
            if unavailable > 0 { "warn" } else { "off" },
            &unavailable.to_string(),
            "agents offline or paused",
        );
        // The memory of the machines of the agents online, as they measured it.
        let (total, available) = inner
            .agents
            .iter()
            .filter(|a| a.online)
            .filter_map(|a| a.machine.as_ref())
            .fold((0u64, 0u64), |(t, f), m| {
                (
                    t + m.memory_total,
                    f + m.memory_available.min(m.memory_total),
                )
            });
        let memory = ((total - available) * 100)
            .checked_div(total)
            .map_or_else(|| "–".to_owned(), |m| format!("{m}%"));
        stat(&mut body, "", &memory, "memory used on agents");
    }
    body.push_str("</ul>");
    if everything {
        body.push_str("<h2>Alerts</h2>");
        if alerts.is_empty() {
            body.push_str("<p class=\"empty\">No alert: all is well.</p>");
        } else {
            body.push_str("<ul class=\"list\">");
            for a in &alerts {
                alert(&mut body, a, false);
            }
            body.push_str("</ul>");
        }
        if !inner.alerts.is_empty() {
            body.push_str("<p class=\"meta\"><a href=\"/alerts\">The alerts before</a></p>");
        }
        if !inner.deployments.is_empty() {
            use runix_deploy::DeploymentState as S;
            body.push_str("<h2>Recent deployments</h2><ul class=\"list\">");
            for d in inner.deployments.iter().rev().take(5) {
                let (class, word) = match d.state {
                    S::Succeeded => ("ok", "succeeded"),
                    S::Failed => ("bad", "failed"),
                    S::Running => ("run", "running"),
                    S::WaitingApproval => ("wait", "waiting for approval"),
                    S::Cancelled => ("off", "cancelled"),
                };
                let _ = write!(
                    body,
                    "<li><a class=\"card\" href=\"/environments\"><div class=\"row\"><span class=\"name\">#{} {} → {}</span>",
                    d.id,
                    esc(&d.environment),
                    esc(&d.version)
                );
                badge(&mut body, (class, word));
                body.push_str("</div></a></li>");
            }
            body.push_str("</ul>");
        }
    }
    body.push_str("<h2>Latest</h2>");
    if ours.is_empty() {
        body.push_str(
            "<p class=\"empty\">Nothing yet: <code>runix pipeline submit --server …</code></p>",
        );
    } else {
        body.push_str("<ul class=\"list\">");
        for (p, outcome) in ours.iter().take(100) {
            let done = p
                .jobs
                .iter()
                .filter(|j| matches!(j.state, JobState::Done(_)))
                .count();
            let _ = write!(
                body,
                "<li><a class=\"card\" href=\"/pipelines/{}\"><div class=\"row\"><span class=\"name\">#{} {}</span>",
                p.id,
                p.id,
                esc(&p.plan.name)
            );
            badge(&mut body, outcome_badge(*outcome));
            let _ = write!(
                body,
                "</div><p class=\"meta\">{done}/{} done · {} @ {}{}</p></a></li>",
                plural(p.jobs.len(), "job"),
                esc(&p.source.repository),
                esc(short(&p.source.revision)),
                runs_for(p.pull_request, p.tag.as_deref(), p.branch.as_deref())
            );
        }
        body.push_str("</ul>");
    }
    // The machines: all of them, or those reserved to the projects of who manages them.
    let mine = !everything
        && who.role.can(runix_auth::Permission::Runners)
        && inner.agents.iter().any(|a| a.managed_by(&who));
    if everything && inner.agents.is_empty() {
        body.push_str("<h2>Agents</h2>");
        body.push_str(
            "<p class=\"empty\">No agent yet: <code>runix agent run --server …</code></p>",
        );
    } else if everything || mine {
        body.push_str("<h2>Agents</h2>");
        body.push_str("<ul class=\"list two\">");
        let taken = crate::room::taken(&inner.agents, &inner.pipelines);
        for (a, taken) in inner.agents.iter().zip(taken) {
            if !a.managed_by(&who) {
                continue;
            }
            let _ = write!(
                body,
                "<li class=\"card\"><div class=\"row\"><a class=\"name\" href=\"/agents/{}\">{}</a>",
                esc(&a.id),
                esc(&a.name)
            );
            badge(
                &mut body,
                if a.online {
                    ("ok", "online")
                } else {
                    ("off", "offline")
                },
            );
            if a.settings.quarantine.is_some() {
                badge(&mut body, ("bad", "quarantine"));
            } else if a.on_pause() {
                badge(&mut body, ("off", "paused"));
            }
            if a.profile.machine.execution == "simulated" {
                badge(&mut body, ("sim", "simulated"));
            }
            let pools = if a.profile.pools.is_empty() {
                "no pool".to_owned()
            } else {
                a.profile.pools.join(", ")
            };
            let reserved: Vec<&str> = a
                .organisations
                .iter()
                .chain(&a.projects)
                .map(String::as_str)
                .collect();
            let reserved = if reserved.is_empty() {
                String::new()
            } else {
                format!(" · reserved to {}", reserved.join(", "))
            };
            let _ = write!(
                body,
                "</div><p class=\"meta\">{} {} · {} · {}/{} running{}{} · seen {} ago</p></li>",
                esc(&a.profile.machine.platform),
                esc(&a.profile.machine.architecture),
                esc(&pools),
                a.running.len(),
                a.capacity,
                held(a, taken),
                esc(&reserved),
                protocol::ago(a.last_heard())
            );
        }
        body.push_str("</ul>");
    }
    body.push_str("<p class=\"sub\"><a href=\"/organisations\">The organisations</a></p>");
    // Its own log, for those who run it.
    if who.role.can(runix_auth::Permission::Admin) {
        body.push_str("<p class=\"sub\"><a href=\"/system\">The log of the server</a></p>");
    }
    let running = ours.iter().any(|(_, o)| o.is_none());
    page(StatusCode::OK, "Pipelines", running, true, &body)
}

fn no_pipeline(inner: &Inner, id: u64) -> Response {
    if inner.had(id) {
        return not_found(&format!("Pipeline #{id} is not kept any more"));
    }
    not_found("No such pipeline")
}

/// What the server refuses to do, and why, with the way back: a phone may have no other.
pub(crate) fn refused(crate::Refusal(code, why): crate::Refusal, back: &str) -> Response {
    let body = format!(
        "<h1>Not done</h1><p class=\"why\">{}</p><p class=\"actions\"><a class=\"quiet button\" href=\"{}\">Back</a></p>",
        esc(&why),
        esc(back)
    );
    page(code, "Not done", false, true, &body)
}

pub(crate) fn not_found(what: &str) -> Response {
    page(
        StatusCode::NOT_FOUND,
        "Not found",
        false,
        true,
        &format!(
            "<a class=\"back\" href=\"/\">← Pipelines</a><h1>{}</h1>",
            esc(what)
        ),
    )
}

/// Milliseconds since 1970, now.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// How the page of a pipeline shows it: in its address, so that it stays when the page
/// comes again by itself, as one that runs does.
#[derive(serde::Deserialize)]
pub(crate) struct Shown {
    zoom: Option<String>,
}

/// The size its graph is drawn at.
#[derive(Clone, Copy, PartialEq)]
enum Zoom {
    /// At most as wide as the page.
    Fit,
    /// Percent.
    At(usize),
}

impl Zoom {
    const SIZES: [usize; 7] = [25, 50, 75, 100, 150, 200, 300];

    fn of(asked: Option<&str>) -> Zoom {
        match asked {
            Some("fit") => Zoom::Fit,
            Some(n) => (n.parse().ok())
                .filter(|n| Self::SIZES.contains(n))
                .map_or(Zoom::At(100), Zoom::At),
            None => Zoom::At(100),
        }
    }

    /// The title of the graph, with what makes it smaller, larger, or as wide as the page.
    fn title(self, id: u64) -> String {
        let now = match self {
            Zoom::Fit => 100,
            Zoom::At(size) => size,
        };
        let to = |size: Option<&usize>, sign: &str, says: &str| {
            size.map_or(String::new(), |size| {
                format!(
                    "<a class=\"quiet button\" href=\"/pipelines/{id}?zoom={size}#graph\" aria-label=\"{says}\">{sign}</a>"
                )
            })
        };
        let smaller = Self::SIZES.iter().rev().find(|s| **s < now);
        let larger = Self::SIZES.iter().find(|s| **s > now);
        let (fit, whole) = if self == Zoom::Fit {
            ("100", "Full size")
        } else {
            ("fit", "Fit")
        };
        format!(
            "<div class=\"row\" id=\"graph\"><h2>Graph</h2><span class=\"row zoom\">{}<a class=\"quiet button\" href=\"/pipelines/{id}?zoom={fit}#graph\">{whole}</a>{}</span></div>",
            to(smaller, "−", "Smaller"),
            to(larger, "+", "Larger")
        )
    }
}

/// The jobs of a pipeline as a graph, drawn by the server: a column per stage (a job
/// stands one column after the last job it needs), an arrow from each job it needs, its
/// state by its colour and in words, how long it ran (or runs), and a link to it. A job
/// allowed to fail is dashed; a running one pulses.
fn graph(id: u64, v: &PipelineView, plan: &runix_workflow::Plan, zoom: Zoom) -> String {
    const MOST_ARROWS: usize = 5_000;
    const W: usize = 184;
    const H: usize = 52;
    const GAP_X: usize = 56;
    const GAP_Y: usize = 14;
    const PAD: usize = 12;
    let at = |stage: usize, row: usize| (PAD + stage * (W + GAP_X), PAD + row * (H + GAP_Y));
    let mut place = vec![(0, 0); plan.jobs.len()];
    let mut rows = 0;
    for (stage, members) in plan.stages.iter().enumerate() {
        for (row, &job) in members.iter().enumerate() {
            if let Some(p) = place.get_mut(job) {
                *p = at(stage, row);
            }
        }
        rows = rows.max(members.len());
    }
    let width = 2 * PAD + (plan.stages.len() * (W + GAP_X)).saturating_sub(GAP_X);
    let mut height = 2 * PAD + (rows * (H + GAP_Y)).saturating_sub(GAP_Y);
    // The arrows: to the next column, a curve; past a column, under the jobs of the
    // columns it passes, not through them.
    let mut edges = String::new();
    // Beyond some thousands nobody follows them, and a browser stops at them.
    let links: usize = plan.jobs.iter().map(|j| j.needs.len()).sum();
    let drawn = if links <= MOST_ARROWS {
        &plan.jobs[..]
    } else {
        &[]
    };
    for (job, planned) in drawn.iter().enumerate() {
        let (x2, y2) = place[job];
        for &need in &planned.needs {
            let (Some(&(x1, y1)), Some(from)) = (place.get(need), plan.jobs.get(need)) else {
                continue;
            };
            let (sx, sy, ex, ey) = (x1 + W, y1 + H / 2, x2, y2 + H / 2);
            let passed = plan
                .stages
                .get(from.stage + 1..planned.stage)
                .unwrap_or_default();
            if passed.is_empty() {
                let mid = (sx + ex) / 2;
                let _ = write!(
                    edges,
                    "<path class=\"e\" d=\"M{sx} {sy}C{mid} {sy} {mid} {ey} {ex} {ey}\" marker-end=\"url(#head)\"/>"
                );
            } else {
                let under = passed.iter().map(Vec::len).max().unwrap_or(0);
                let cy = PAD + under * (H + GAP_Y) - GAP_Y / 2;
                height = height.max(cy + PAD);
                let (a, b) = (sx + GAP_X / 2, ex - GAP_X / 2);
                let _ = write!(
                    edges,
                    "<path class=\"e\" d=\"M{sx} {sy}C{a} {sy} {a} {cy} {} {cy}L{} {cy}C{b} {cy} {b} {ey} {ex} {ey}\" marker-end=\"url(#head)\"/>",
                    sx + GAP_X,
                    ex - GAP_X
                );
            }
        }
    }
    let (class, size) = match zoom {
        Zoom::Fit => ("dag fit", 100),
        Zoom::At(size) => ("dag", size),
    };
    let mut svg = format!(
        "<div class=\"{class}\"><svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\" viewBox=\"0 0 {width} {height}\" role=\"img\" aria-label=\"The jobs of the pipeline and what each needs\"><defs><marker id=\"head\" viewBox=\"0 0 8 8\" refX=\"8\" refY=\"4\" markerWidth=\"8\" markerHeight=\"8\" orient=\"auto\"><path class=\"head\" d=\"M0 0L8 4L0 8z\"/></marker></defs>",
        width * size / 100,
        height * size / 100
    );
    svg.push_str(&edges);
    let now = now_ms();
    for (index, (job, planned)) in v.jobs.iter().zip(&plan.jobs).enumerate() {
        let (x, y) = place[index];
        let (class, word) = state_badge(&job.state);
        let ran = job.started_at.map(|start| {
            let end = job.ended_at.unwrap_or(now);
            took(Duration::from_millis(end.saturating_sub(start)))
        });
        let mut name: String = job.id.chars().take(22).collect();
        if job.id.chars().count() > 22 {
            name.push('…');
        }
        let detail = match ran {
            Some(ran) => format!("{word} · {ran}"),
            None => word.to_owned(),
        };
        let _ = write!(
            svg,
            "<a href=\"/pipelines/{id}/jobs/{index}\" class=\"{class}{}\"><title>{}: {}{}</title><rect x=\"{x}\" y=\"{y}\" width=\"{W}\" height=\"{H}\" rx=\"10\"/><text x=\"{}\" y=\"{}\">{}</text><text class=\"t2\" x=\"{}\" y=\"{}\">{}</text></a>",
            if planned.allow_failure { " opt" } else { "" },
            esc(&job.id),
            esc(&detail),
            if planned.allow_failure {
                " (allowed to fail)"
            } else {
                ""
            },
            x + 12,
            y + 22,
            esc(&name),
            x + 12,
            y + 40,
            esc(&detail)
        );
    }
    svg.push_str("</svg></div>");
    if links > MOST_ARROWS {
        let _ = write!(
            svg,
            "<p class=\"sub\">The {links} dependencies between these jobs are too many to be drawn.</p>"
        );
    }
    svg
}

pub(crate) async fn pipeline(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(shown): Query<Shown>,
) -> Response {
    let zoom = Zoom::of(shown.zoom.as_deref());
    let mut inner = server.inner.lock().await;
    let Some(who) = session(&server, &mut inner, &headers) else {
        return to_login();
    };
    let runs = who.role.can(runix_auth::Permission::Run);
    let approves = who.role.can(runix_auth::Permission::Approve);
    inner.sweep(server.config.offline_after);
    inner.explain();
    server.persist_quietly(&mut inner).await;
    let Some((v, plan, signed, rebuilt, left, coverage, state)) =
        inner.pipelines.iter().find(|p| p.id == id).map(|p| {
            (
                view(p),
                p.plan.clone(),
                crate::provenance::signed(p),
                crate::rebuild::of(&inner, p),
                crate::advice::left(&inner, p),
                crate::folded::covered(p.jobs.iter().filter_map(|j| j.coverage.as_ref())),
                (p.done, p.held, p.paused),
            )
        })
    else {
        return no_pipeline(&inner, id);
    };
    let (over, held, paused) = state;
    // The page is written from these, without keeping everyone waiting.
    let pair = crate::replay::Pair::find(&inner, id);
    drop(inner);
    let mut body = String::from("<a class=\"back\" href=\"/\">← Pipelines</a>");
    let _ = write!(
        body,
        "<div class=\"row\"><h1>#{} {}</h1>",
        v.id,
        esc(&v.name)
    );
    badge(&mut body, outcome_badge(v.outcome));
    let _ = write!(
        body,
        "</div><p class=\"sub\">{} @ {}{}{}{}{}</p>{}{}{}{}<h2>Jobs</h2><ul class=\"list\">",
        esc(&v.source.repository),
        esc(short(&v.source.revision)),
        runs_for(v.pull_request, v.tag.as_deref(), v.branch.as_deref()),
        v.after.map_or_else(String::new, |id| format!(
            " · after <a href=\"/pipelines/{id}\">#{id}</a>"
        )),
        // Said only when it is not the usual one.
        if v.priority == runix_workflow::Priority::Normal {
            String::new()
        } else {
            format!(" · {} priority", v.priority)
        },
        left.map_or(String::new(), |ms| format!(
            " · about {} left",
            runix_runner::efficiency::human(ms)
        )),
        if v.parameters.is_empty() {
            String::new()
        } else {
            let list: Vec<String> = (v.parameters.iter())
                .map(|(name, value)| format!("{} = {}", esc(name), esc(value)))
                .collect();
            format!("<p class=\"sub\">With {}</p>", list.join(" · "))
        },
        signed.map_or_else(String::new, |origin| format!(
            "<p class=\"sub\">Provenance signed: {}</p>",
            origin.says()
        )),
        zoom.title(id),
        graph(id, &v, &plan, zoom)
    );
    for (index, job) in v.jobs.iter().enumerate() {
        let _ = write!(
            body,
            "<li><a class=\"card\" href=\"/pipelines/{id}/jobs/{index}\"><div class=\"row\"><span class=\"name\">{}</span>",
            esc(&job.id)
        );
        badge(&mut body, state_badge(&job.state));
        body.push_str("</div>");
        let mut meta = Vec::new();
        if let Some(agent) = &job.agent {
            meta.push(format!("on {}", esc(agent)));
        }
        if job.attempts > 1 {
            meta.push(format!("{} attempts", job.attempts));
        }
        // What it waits for, by name.
        let needs: Vec<&str> = plan
            .jobs
            .get(index)
            .map(|p| {
                p.needs
                    .iter()
                    .filter_map(|&n| v.jobs.get(n))
                    .map(|j| j.id.as_str())
                    .collect()
            })
            .unwrap_or_default();
        if !needs.is_empty() {
            let when = match plan.jobs.get(index).map(|p| p.when) {
                Some(runix_workflow::When::Failure) => ", once one before it failed",
                Some(runix_workflow::When::Always) => ", however they end",
                _ => "",
            };
            meta.push(format!("after {}{when}", esc(&needs.join(", "))));
        }
        if let (Some(start), end) = (job.started_at, job.ended_at) {
            meta.push(took(Duration::from_millis(
                end.unwrap_or_else(now_ms).saturating_sub(start),
            )));
        }
        if let Some(Some(r)) = rebuilt.get(index) {
            meta.push(format!(
                "built again{}: {}",
                r.agent
                    .as_ref()
                    .map_or(String::new(), |a| format!(" on {}", esc(a))),
                crate::rebuild::word(r.verdict).1
            ));
        }
        if !meta.is_empty() {
            let _ = write!(body, "<p class=\"meta\">{}</p>", meta.join(" · "));
        }
        let why = match &job.state {
            JobState::Done(Status::Failed { step, code }) => Some(match code {
                Some(code) => format!("{}, exit code {code}", job.step(*step)),
                None => job.step(*step),
            }),
            JobState::Done(Status::TimedOut { step }) => {
                Some(format!("out of time at {}", job.step(*step)))
            }
            JobState::Done(Status::Skipped(why) | Status::Unavailable(why)) => Some(why.clone()),
            JobState::Done(Status::Reused(run)) => Some(format!("passed in run #{run}")),
            JobState::Queued => job.waiting.clone(),
            _ => None,
        };
        if let Some(why) = why {
            let _ = write!(body, "<p class=\"why\">{}</p>", esc(&why));
        }
        body.push_str("</a></li>");
    }
    body.push_str("</ul>");
    // What its jobs covered, together.
    if let Some(coverage) = &coverage {
        covered(&mut body, coverage);
    }
    // The logs of its jobs together, as they were written.
    if v.jobs.iter().any(|j| j.started_at.is_some()) {
        let _ = write!(
            body,
            "<p class=\"pages\"><span>The logs of its jobs, together</span><a href=\"/pipelines/{id}/log.txt\" download>Download</a><a href=\"/pipelines/{id}/log.txt?timestamps=true\" download>with timestamps</a></p>"
        );
    }
    // A replay, compared with what it replays.
    let compared = match pair {
        Some(pair) => Some(crate::replay::comparison(pair, &server).await),
        None => None,
    };
    if let Some(c) = compared {
        let _ = write!(
            body,
            "<h2>Replay of <a href=\"/pipelines/{0}\">#{0}</a></h2><div class=\"card\"><div class=\"row\"><span class=\"name\">Reproducibility</span>",
            c.original
        );
        badge(
            &mut body,
            match c.reproducible {
                None if c.done() => ("off", "nothing to compare"),
                None => ("run", "comparing"),
                Some(true) => ("ok", "reproducible"),
                Some(false) => ("bad", "not reproducible"),
            },
        );
        body.push_str("</div><ul class=\"files\">");
        for job in &c.jobs {
            let _ = write!(body, "<li><span class=\"name\">{}</span> ", esc(&job.id));
            badge(&mut body, crate::rebuild::word(job.verdict));
            if let Some(on) = job.on() {
                let _ = write!(body, "<p class=\"meta\">{}</p>", esc(&on));
            }
            for difference in &job.differences {
                let _ = write!(body, "<p class=\"why\">{}</p>", esc(difference));
            }
            for cause in &job.causes {
                let _ = write!(body, "<p class=\"meta\">{}</p>", esc(cause));
            }
            body.push_str("</li>");
        }
        body.push_str("</ul></div>");
    }
    if v.outcome.is_some() {
        let _ = write!(
            body,
            "<form class=\"actions\" method=\"post\" action=\"/pipelines/{id}/replay\"><button>Replay at the same commit</button><p class=\"meta\">The same plan and inputs, run again, then compared job by job.</p></form>"
        );
        if crate::assistant::may(&server, crate::AssistantAbout::Pipelines) {
            ask_assistant(
                &mut body,
                &format!("/pipelines/{id}/summary"),
                "Sum up with the assistant",
                "Sends its jobs, its failed tests and what it changes, no line of its logs, to the model of the server.",
            );
        }
    }
    if !over {
        let mut one = |action: &str, label: &str, then: &str| {
            let _ = write!(
                body,
                "<form class=\"actions\" method=\"post\" action=\"/pipelines/{id}/{action}\"><button{}>{label}</button><p class=\"meta\">{then}</p></form>",
                if action == "approve" {
                    ""
                } else {
                    " class=\"quiet\""
                }
            );
        };
        if held {
            if approves {
                one(
                    "approve",
                    "Approve",
                    "It is of a pull request from a fork: its jobs run only then.",
                );
            }
        } else if runs {
            if paused {
                one("resume", "Resume", "Its jobs that wait start again.");
            } else {
                one(
                    "pause",
                    "Pause",
                    "The jobs that run go on; no other starts.",
                );
            }
        }
        if runs {
            sure(
                &mut body,
                "Cancel this pipeline",
                &format!("/pipelines/{id}/cancel"),
            );
        }
    }
    page(StatusCode::OK, &v.name, v.outcome.is_none(), true, &body)
}

/// A button that asks the assistant of the server, with what it sends.
fn ask_assistant(body: &mut String, action: &str, label: &str, sends: &str) {
    let _ = write!(
        body,
        "<form class=\"actions\" method=\"post\" action=\"{action}\"><button>{label}</button><p class=\"meta\">{sends}</p></form>"
    );
}

/// What the assistant answered, as a page; what it was sent under it.
fn assistant_page(
    back: (&str, &str),
    title: &str,
    said: Result<(String, String, String), crate::Refusal>,
) -> Response {
    let mut body = format!(
        "<a class=\"back\" href=\"{}\">← {}</a><h1>{}</h1>",
        back.0,
        esc(back.1),
        esc(title)
    );
    let code = match said {
        Ok((text, model, sent)) => {
            let _ = write!(
                body,
                "<pre class=\"log\">{}</pre><p class=\"meta\">Written by {}, a model: it may be wrong. {}</p>",
                esc(&text),
                esc(&model),
                esc(&sent)
            );
            StatusCode::OK
        }
        Err(crate::Refusal(code, why)) => {
            let _ = write!(body, "<p class=\"why\">{}</p>", esc(&why));
            code
        }
    };
    page(code, title, false, true, &body)
}

/// Why a job failed, asked of the assistant by a signed-in person.
pub(crate) async fn explain(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((id, index)): Path<(u64, usize)>,
) -> Response {
    if !signed_in(&server, &mut *server.inner.lock().await, &headers) {
        return to_login();
    }
    let said = crate::assistant::explained(&server, id, index).await;
    assistant_page(
        (&format!("/pipelines/{id}/jobs/{index}"), "The job"),
        "Why it failed",
        said.map(|e| {
            let sent = format!("It was sent {} of the log.", plural(e.lines, "line"));
            (e.explanation, e.model, sent)
        }),
    )
}

/// A pipeline summed up by the assistant, for a signed-in person.
pub(crate) async fn pipeline_summary(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    let Some(who) = session(&server, &mut *server.inner.lock().await, &headers) else {
        return to_login();
    };
    let said = crate::assistant::pipeline_summed(&server, &who, id).await;
    assistant_page(
        (&format!("/pipelines/{id}"), "The pipeline"),
        &format!("Pipeline #{id}, summed up"),
        said.map(|s| (s.summary, s.model, "It was sent no line of a log.".into())),
    )
}

/// A release summed up by the assistant, for a signed-in person.
pub(crate) async fn release_summary(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(version): Path<String>,
) -> Response {
    if !signed_in(&server, &mut *server.inner.lock().await, &headers) {
        return to_login();
    }
    let said = crate::assistant::release_summed(&server, &version).await;
    assistant_page(
        (
            &format!("/releases/{}", runix_runner::protocol::encode(&version)),
            "The release",
        ),
        &format!("{version}, summed up"),
        said.map(|s| {
            let sent =
                "It was sent the notes, the names of the files and the known vulnerabilities.";
            (s.summary, s.model, sent.into())
        }),
    )
}

/// Replays a pipeline, for a signed-in person.
pub(crate) async fn replay(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    let Some(who) = session(&server, &mut *server.inner.lock().await, &headers) else {
        return to_login();
    };
    match crate::replay::start(&server, id, &Default::default(), &who, None).await {
        Ok((new, _)) => Redirect::to(&format!("/pipelines/{new}")).into_response(),
        Err(_) => not_found("No such pipeline"),
    }
}

/// Does what is asked of a pipeline, for a signed-in person allowed to, then shows it.
async fn turn_pipeline(
    server: &Shared,
    headers: &HeaderMap,
    id: u64,
    what: crate::control::Act,
) -> Response {
    if !signed_in(server, &mut *server.inner.lock().await, headers) {
        return to_login();
    }
    let page = format!("/pipelines/{id}");
    match crate::control::turned(server, id, what).await {
        Ok(_) => Redirect::to(&page).into_response(),
        Err(refusal) => refused(refusal, &page),
    }
}

pub(crate) async fn pipeline_cancel(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    turn_pipeline(&server, &headers, id, crate::control::Act::Cancel).await
}

pub(crate) async fn pipeline_pause(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    turn_pipeline(&server, &headers, id, crate::control::Act::Pause).await
}

pub(crate) async fn pipeline_resume(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    turn_pipeline(&server, &headers, id, crate::control::Act::Resume).await
}

pub(crate) async fn pipeline_approve(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    turn_pipeline(&server, &headers, id, crate::control::Act::Approve).await
}

/// Stops a job, then shows it.
pub(crate) async fn job_cancel(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((id, index)): Path<(u64, usize)>,
) -> Response {
    if !signed_in(&server, &mut *server.inner.lock().await, &headers) {
        return to_login();
    }
    let page = format!("/pipelines/{id}/jobs/{index}");
    match crate::control::cancelled(&server, id, index).await {
        Ok(_) => Redirect::to(&page).into_response(),
        Err(refusal) => refused(refusal, &page),
    }
}

/// Approves a manual job, for a signed-in person allowed to, then shows it.
pub(crate) async fn approve(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((id, index)): Path<(u64, usize)>,
) -> Response {
    {
        let mut inner = server.inner.lock().await;
        if !signed_in(&server, &mut inner, &headers) {
            return to_login();
        }
    }
    match crate::control::approved(&server, id, index).await {
        Ok(_) => Redirect::to(&format!("/pipelines/{id}/jobs/{index}")).into_response(),
        Err(refusal) => refused(refusal, &format!("/pipelines/{id}/jobs/{index}")),
    }
}

/// Runs a job again, for a signed-in person allowed to, then shows it.
pub(crate) async fn retry(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((id, index)): Path<(u64, usize)>,
) -> Response {
    let Some(who) = session(&server, &mut *server.inner.lock().await, &headers) else {
        return to_login();
    };
    match crate::control::retried(&server, &who, id, index).await {
        Ok(_) => Redirect::to(&format!("/pipelines/{id}/jobs/{index}")).into_response(),
        Err(refusal) => refused(refusal, &format!("/pipelines/{id}/jobs/{index}")),
    }
}

/// Lines of a log shown at once.
const LOG_PAGE: usize = 500;

/// A text with its ANSI escape sequences (colours, bold…) left out.
pub(crate) fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        skip_escape(&mut chars);
    }
    out
}

/// Past an escape sequence whose ESC was read: `ESC [ … final` (CSI), `ESC ] … BEL`
/// or `ESC ] … ESC \` (OSC), or `ESC` and one character. The parameters of a CSI are
/// given back with its final character.
fn skip_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<(String, char)> {
    match chars.next()? {
        '[' => {
            let mut params = String::new();
            for c in chars.by_ref() {
                if ('\u{40}'..='\u{7e}').contains(&c) {
                    return Some((params, c));
                }
                params.push(c);
            }
            None
        }
        ']' => {
            while let Some(c) = chars.next() {
                if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                    break;
                }
            }
            None
        }
        _ => None,
    }
}

/// The style of the text so far, as ANSI SGR sequences set it.
#[derive(Clone, Copy, Default, PartialEq)]
struct Style {
    fg: Option<u8>,
    bg: Option<u8>,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
}

impl Style {
    /// Changed by the parameters of an SGR sequence (`ESC [ 1;31 m`).
    fn apply(&mut self, params: &str) {
        let codes: Vec<u16> = if params.is_empty() {
            vec![0]
        } else {
            params.split(';').map(|p| p.parse().unwrap_or(0)).collect()
        };
        let mut i = 0;
        while i < codes.len() {
            match codes[i] {
                0 => *self = Style::default(),
                1 => self.bold = true,
                2 => self.dim = true,
                3 => self.italic = true,
                4 => self.underline = true,
                22 => (self.bold, self.dim) = (false, false),
                23 => self.italic = false,
                24 => self.underline = false,
                c @ 30..=37 => self.fg = Some((c - 30) as u8),
                39 => self.fg = None,
                c @ 40..=47 => self.bg = Some((c - 40) as u8),
                49 => self.bg = None,
                c @ 90..=97 => self.fg = Some((c - 90 + 8) as u8),
                c @ 100..=107 => self.bg = Some((c - 100) as u8),
                // 256 colours: the first 16 are those above; a true colour is left out.
                c @ (38 | 48) => {
                    let colour = match codes.get(i + 1) {
                        Some(5) => {
                            i += 2;
                            codes.get(i).filter(|n| **n < 16).map(|n| *n as u8)
                        }
                        Some(2) => {
                            i += 4;
                            None
                        }
                        _ => None,
                    };
                    if c == 38 {
                        self.fg = colour;
                    } else {
                        self.bg = colour.map(|n| n % 8);
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    fn classes(&self) -> String {
        let mut c = Vec::new();
        if let Some(f) = self.fg {
            c.push(format!("f{f}"));
        }
        if let Some(b) = self.bg {
            c.push(format!("g{b}"));
        }
        for (on, name) in [
            (self.bold, "a-b"),
            (self.dim, "a-d"),
            (self.italic, "a-i"),
            (self.underline, "a-u"),
        ] {
            if on {
                c.push(name.to_owned());
            }
        }
        c.join(" ")
    }
}

/// A line of a log in HTML: its text escaped, its ANSI colours and weights as classes
/// (the page allows no inline style), its other escape sequences left out.
pub(crate) fn ansi(text: &str) -> String {
    let mut out = String::new();
    let mut style = Style::default();
    let mut run = String::new();
    let flush = |out: &mut String, run: &mut String, style: &Style| {
        if run.is_empty() {
            return;
        }
        let classes = style.classes();
        if classes.is_empty() {
            out.push_str(&esc(run));
        } else {
            let _ = write!(out, "<span class=\"{classes}\">{}</span>", esc(run));
        }
        run.clear();
    };
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            run.push(c);
            continue;
        }
        if let Some((params, 'm')) = skip_escape(&mut chars) {
            let mut next = style;
            next.apply(&params);
            if next != style {
                flush(&mut out, &mut run, &style);
                style = next;
            }
        }
    }
    flush(&mut out, &mut run, &style);
    out
}

/// A value for the query of an address: every byte but the unreserved ones encoded.
fn url_encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// A text escaped, every place it holds `needle` (any case) marked.
fn marked(text: &str, needle: &str) -> String {
    let lower = text.to_lowercase();
    let wanted = needle.to_lowercase();
    // Marked only where lowering kept the offsets (ASCII and most scripts).
    if wanted.is_empty() || lower.len() != text.len() {
        return esc(text);
    }
    let mut out = String::new();
    let mut at = 0;
    while let Some(found) = lower[at..].find(&wanted) {
        let start = at + found;
        let end = start + wanted.len();
        if !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            break;
        }
        out.push_str(&esc(&text[at..start]));
        let _ = write!(out, "<mark>{}</mark>", esc(&text[start..end]));
        at = end;
    }
    out.push_str(&esc(&text[at..]));
    out
}

/// What the log of a job is narrowed to: a text, a stream, a level, a page.
#[derive(serde::Deserialize)]
pub(crate) struct LogQuery {
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    stream: Option<String>,
    #[serde(default)]
    level: Option<String>,
    #[serde(default)]
    page: Option<usize>,
}

/// The log of a job, to save: the text the API gives, as a file.
pub(crate) async fn log_text(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((id, index)): Path<(u64, usize)>,
    Query(asked): Query<crate::LogText>,
) -> Response {
    let mut inner = server.inner.lock().await;
    if !signed_in(&server, &mut inner, &headers) {
        return to_login();
    }
    let Some(job) = inner
        .pipelines
        .iter()
        .find(|p| p.id == id)
        .and_then(|p| p.jobs.get(index))
    else {
        return not_found("No such job");
    };
    let how = match asked.rendering() {
        Ok(how) => how,
        Err(e) => return (StatusCode::BAD_REQUEST, e).into_response(),
    };
    // Nobody waits while it is written out.
    let log = job.log.clone();
    drop(inner);
    let log = match log.whole() {
        Ok(log) => log,
        Err(e) => return (StatusCode::SERVICE_UNAVAILABLE, e).into_response(),
    };
    (
        [
            (header::CONTENT_TYPE, crate::log_type(how).to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!(
                    "attachment; filename=\"pipeline-{id}-job-{index}.{}\"",
                    if how.json { "jsonl" } else { "log" }
                ),
            ),
        ],
        crate::log_text(&log, 0, how),
    )
        .into_response()
}

/// The log of a pipeline, every job's lines in the order they were written, to save.
pub(crate) async fn pipeline_log_text(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(asked): Query<crate::LogText>,
) -> Response {
    let mut inner = server.inner.lock().await;
    if !signed_in(&server, &mut inner, &headers) {
        return to_login();
    }
    let Some(p) = inner.pipelines.iter().find(|p| p.id == id) else {
        return no_pipeline(&inner, id);
    };
    let how = match asked.rendering() {
        Ok(how) => how,
        Err(e) => return (StatusCode::BAD_REQUEST, e).into_response(),
    };
    // Nobody waits while it is written out.
    let p = p.clone();
    drop(inner);
    (
        [
            (header::CONTENT_TYPE, crate::log_type(how).to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!(
                    "attachment; filename=\"pipeline-{id}.{}\"",
                    if how.json { "jsonl" } else { "log" }
                ),
            ),
        ],
        crate::pipeline_text(&p, how),
    )
        .into_response()
}

/// Lines of a log kept by the server (of an agent, its own), each numbered, dated and
/// of its level, inside a `<pre class="log">`.
fn numbered(body: &mut String, lines: &[runix_runner::protocol::Line]) {
    for (i, line) in lines.iter().enumerate() {
        let number = i + 1;
        let level = match crate::levels::level(line) {
            Level::Error => " lv-error",
            Level::Warning => " lv-warning",
            Level::Debug => " lv-debug",
            Level::Info => "",
        };
        let time = line.at.map_or_else(String::new, |at| {
            let instant = crate::instant(at);
            format!(
                "<time class=\"ts\" datetime=\"{instant}\" title=\"{instant}\">{}</time>",
                &instant[11..19]
            )
        });
        let _ = write!(
            body,
            "<span id=\"L{number}\" class=\"{}{level}\"><a class=\"ln\" href=\"#L{number}\">{number}</a>{time}{}</span>",
            crate::structured::stream_name(line.stream),
            ansi(&line.text)
        );
    }
}

/// The log of the server itself: its own events, the newest last.
pub(crate) async fn system(State(server): State<Shared>, headers: HeaderMap) -> Response {
    let mut inner = server.inner.lock().await;
    if !signed_in(&server, &mut inner, &headers) {
        return to_login();
    }
    drop(inner);
    let lines = crate::system::lines();
    let mut body =
        String::from("<a class=\"back\" href=\"/\">← Pipelines</a><h1>The server</h1><h2>Log</h2>");
    if lines.is_empty() {
        body.push_str("<p class=\"empty\">Nothing reported yet.</p>");
    } else {
        let errors = lines
            .iter()
            .filter(|l| crate::levels::level(l) == Level::Error)
            .count();
        let warnings = lines
            .iter()
            .filter(|l| crate::levels::level(l) == Level::Warning)
            .count();
        let _ = write!(
            body,
            "<p class=\"pages\"><span>{} events (the last {} are kept) · {errors} error{} · {warnings} warning{}</span></p><pre class=\"log\">",
            lines.len(),
            crate::SYSTEM_LOG,
            if errors == 1 { "" } else { "s" },
            if warnings == 1 { "" } else { "s" }
        );
        numbered(&mut body, &lines);
        body.push_str("</pre>");
    }
    page(StatusCode::OK, "The server", false, true, &body)
}

/// ` · 4 of 8 CPUs, 8 GB of 16 GB reserved`: what the jobs of an agent hold of its
/// machine, when they hold something.
fn held(a: &crate::Agent, taken: runix_scheduler::Taken) -> String {
    let m = &a.profile.machine;
    taken
        .of_machine(m.cpus, m.memory, m.gpus)
        .map_or(String::new(), |held| format!(" · {held}"))
}

/// An agent and its own log: what it said, and what the server noted about it.
pub(crate) async fn agent(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    let mut inner = server.inner.lock().await;
    let Some(who) = session(&server, &mut inner, &headers) else {
        return to_login();
    };
    inner.sweep(server.config.offline_after);
    // One reserved to others is not there for who is limited to some projects.
    let mut managed = inner.agents.iter().filter(|a| a.managed_by(&who));
    let Some(a) = managed
        .clone()
        .find(|a| a.id == name)
        .or_else(|| managed.find(|a| a.name == name))
    else {
        return not_found("No such agent");
    };
    let mut body = format!(
        "<a class=\"back\" href=\"/\">← Pipelines</a><div class=\"row\"><h1>{}</h1>",
        esc(&a.name)
    );
    badge(
        &mut body,
        if a.online {
            ("ok", "online")
        } else {
            ("off", "offline")
        },
    );
    if a.settings.quarantine.is_some() {
        badge(&mut body, ("bad", "quarantine"));
    } else if a.on_pause() {
        badge(&mut body, ("off", "paused"));
    }
    let m = &a.profile.machine;
    let _ = write!(
        body,
        "</div><p class=\"sub\">{} · {} {} · {} CPUs · {}/{} running{} · seen {} ago</p>",
        esc(&a.id),
        esc(&m.platform),
        esc(&m.architecture),
        m.cpus,
        a.running.len(),
        a.capacity,
        held(a, crate::room::taken_by(a, &inner.pipelines)),
        protocol::ago(a.last_heard())
    );
    // Why it takes no job, or what is wrong with it.
    let clock = a.clock().map(|c| {
        format!(
            "its clock is {} that of the server",
            protocol::clock_said(c)
        )
    });
    let compliant = a
        .noncompliant
        .as_ref()
        .map(|why| format!("it does not comply with the policies: {why}"));
    let quarantine = a.settings.quarantine.as_ref().map(|q| {
        let since = crate::epoch_millis(std::time::SystemTime::now()).saturating_sub(q.since);
        format!(
            "it was put {} (by {}, {} ago)",
            q.said(),
            q.by,
            protocol::ago(since / 1000)
        )
    });
    for why in [quarantine, compliant, a.disk_full(), clock]
        .into_iter()
        .flatten()
    {
        let _ = write!(body, "<p class=\"why\">{}</p>", esc(&why));
    }
    let tools: Vec<String> = a
        .profile
        .capabilities
        .iter()
        .filter(|c| c.available)
        .map(|c| {
            format!(
                "{} <span class=\"meta\">{}</span>",
                esc(&c.name),
                esc(&c.detail)
            )
        })
        .collect();
    if !tools.is_empty() {
        let _ = write!(
            body,
            "<h2>Tools</h2><ul class=\"tools\"><li>{}</li></ul>",
            tools.join("</li><li>")
        );
    }
    let (action, label, then) = if a.settings.quarantine.is_some() {
        (
            "resume",
            "Resume",
            "Its jobs were taken from it, and it takes no other until it is resumed.",
        )
    } else if a.paused {
        (
            "resume",
            "Resume",
            "It takes no new job until it is resumed.",
        )
    } else {
        (
            "pause",
            "Pause",
            "It finishes the jobs it runs and takes no new one, until it is resumed.",
        )
    };
    let _ = write!(
        body,
        "<form class=\"actions\" method=\"post\" action=\"/agents/{}/{action}\"><button>{label}</button><p class=\"meta\">{then}</p></form>",
        esc(&a.id)
    );
    if a.settings.quarantine.is_none() {
        let _ = write!(
            body,
            "<form class=\"actions\" method=\"post\" action=\"/agents/{}/quarantine\"><label>Reason<input name=\"reason\" maxlength=\"500\"></label><button>Quarantine</button><p class=\"meta\">The jobs it runs are stopped at once and go back to the queue; it takes no other until it is resumed.</p></form>",
            esc(&a.id)
        );
    }
    if let Some(group) = a.paused_group() {
        let _ = write!(
            body,
            "<p class=\"meta\">Its group {} is paused: it takes no new job until the group is resumed (<code>runix agent group resume {0}</code>).</p>",
            esc(group)
        );
    }
    body.push_str("<h2>Log</h2>");
    if a.log.is_empty() {
        body.push_str("<p class=\"empty\">Nothing said yet.</p>");
    } else {
        let _ = write!(
            body,
            "<p class=\"pages\"><span>{} (the last {} are kept) · the agent's own on <em>out</em>, the server's on <em>runix</em></span></p><pre class=\"log\">",
            plural(a.log.len(), "line"),
            crate::AGENT_LOG
        );
        let lines: Vec<_> = a.log.iter().cloned().collect();
        numbered(&mut body, &lines);
        body.push_str("</pre>");
    }
    page(StatusCode::OK, &a.name, a.online, true, &body)
}

/// Pauses an agent, for a signed-in person who manages it, then shows it.
pub(crate) async fn agent_pause(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(agent): Path<String>,
) -> Response {
    agent_turned(&server, &headers, &agent, Turn::Pause).await
}

/// Puts it in quarantine, for the reason given.
pub(crate) async fn agent_quarantine(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(agent): Path<String>,
    Form(asked): Form<protocol::SetQuarantine>,
) -> Response {
    agent_turned(&server, &headers, &agent, Turn::Quarantine(asked.reason)).await
}

/// Resumes it.
pub(crate) async fn agent_resume(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(agent): Path<String>,
) -> Response {
    agent_turned(&server, &headers, &agent, Turn::Resume).await
}

async fn agent_turned(server: &Shared, headers: &HeaderMap, agent: &str, to: Turn) -> Response {
    let mut inner = server.inner.lock().await;
    let Some(who) = session(server, &mut inner, headers) else {
        return to_login();
    };
    match crate::runners::turn(server, &mut inner, &who, agent, to).await {
        Ok(i) => Redirect::to(&format!("/agents/{}", inner.agents[i].id)).into_response(),
        Err(crate::Refusal(StatusCode::NOT_FOUND, _)) => not_found("No such agent"),
        Err(refusal) => refused(refusal, "/"),
    }
}

pub(crate) async fn job(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((id, index)): Path<(u64, usize)>,
    Query(query): Query<LogQuery>,
) -> Response {
    let mut inner = server.inner.lock().await;
    let Some(who) = session(&server, &mut inner, &headers) else {
        return to_login();
    };
    let runs = who.role.can(runix_auth::Permission::Run);
    drop(inner);
    server.bring_log(id, index).await;
    let inner = server.inner.lock().await;
    let Some(p) = inner.pipelines.iter().find(|p| p.id == id) else {
        return no_pipeline(&inner, id);
    };
    let (Some(planned), Some(job)) = (p.plan.jobs.get(index), p.jobs.get(index)) else {
        return not_found("No such job");
    };
    let mut body = format!(
        "<a class=\"back\" href=\"/pipelines/{id}\">← #{id} {}</a><div class=\"row\"><h1>{}</h1>",
        esc(&p.plan.name),
        esc(&planned.id)
    );
    badge(&mut body, state_badge(&job.state));
    body.push_str("</div>");
    // Where, for how long, how it ended, which attempt.
    let mut sub = Vec::new();
    if let Some(agent) = &job.agent {
        sub.push(format!("on {}", esc(agent)));
    }
    if let Some(started) = job.started {
        let end = job.ended.unwrap_or_else(std::time::SystemTime::now);
        sub.push(took(end.duration_since(started).unwrap_or_default()));
    }
    if let JobState::Done(Status::Failed {
        code: Some(code), ..
    }) = &job.state
    {
        sub.push(format!("exit code {code}"));
    }
    if job.attempts > 1 {
        sub.push(format!("attempt {}", job.attempts));
    }
    if !sub.is_empty() {
        let _ = write!(body, "<p class=\"sub\">{}</p>", sub.join(" · "));
    }
    // Why it did not pass, read from its state, its steps and its log.
    let log = job.log.lines();
    if let Some(d) = crate::diagnose::diagnose(planned, &job.state, &log, job.usage.as_ref()) {
        let _ = write!(
            body,
            "<h2>Diagnosis</h2><div class=\"card diagnosis\"><p class=\"name\">{}</p>",
            esc(&d.summary)
        );
        if let Some(command) = &d.command {
            let _ = write!(
                body,
                "<p class=\"meta\">step <code>{}</code></p>",
                esc(command)
            );
        }
        for hint in &d.hints {
            let _ = write!(body, "<p class=\"why\">{}</p>", esc(hint));
        }
        if !d.lines.is_empty() {
            body.push_str("<pre class=\"log\">");
            for line in &d.lines {
                let page = line.number.div_ceil(LOG_PAGE);
                let _ = write!(
                    body,
                    "<span><a class=\"ln\" href=\"/pipelines/{id}/jobs/{index}?page={page}#L{0}\">{0}</a>{1}</span>",
                    line.number,
                    esc(&line.text)
                );
            }
            body.push_str("</pre>");
        }
        body.push_str("</div>");
    }
    // One that runs, or waits: stopped from here.
    if runs
        && matches!(
            job.state,
            JobState::Queued | JobState::Running | JobState::Done(Status::WaitingApproval)
        )
    {
        sure(
            &mut body,
            "Cancel this job",
            &format!("/pipelines/{id}/jobs/{index}/cancel"),
        );
    }
    // A job that ended without passing: run again from here.
    if matches!(
        job.state,
        JobState::Done(
            Status::Failed { .. }
                | Status::TimedOut { .. }
                | Status::Cancelled(_)
                | Status::Unavailable(_)
        )
    ) {
        let _ = write!(
            body,
            "<form class=\"actions\" method=\"post\" action=\"/pipelines/{id}/jobs/{index}/retry\"><button>Run again</button><p class=\"meta\">A new attempt of this job, then of the jobs left out because it did not pass.{}</p></form>",
            if planned.manual {
                " It is manual: asked by someone who may not approve it, it waits for an approval again."
            } else {
                ""
            }
        );
    }
    if matches!(
        job.state,
        JobState::Done(Status::Failed { .. } | Status::TimedOut { .. })
    ) && crate::assistant::may(&server, crate::AssistantAbout::Failures)
    {
        ask_assistant(
            &mut body,
            &format!("/pipelines/{id}/jobs/{index}/explain"),
            "Explain with the assistant",
            "Sends the failed step and the last lines of this log, secrets hidden, to the model of the server.",
        );
    }
    // A manual job that waits: approved from here, it runs (and what waited for it).
    if job.state == JobState::Done(Status::WaitingApproval) {
        let _ = write!(
            body,
            "<form class=\"actions\" method=\"post\" action=\"/pipelines/{id}/jobs/{index}/approve\"><button>Approve and run</button><p class=\"meta\">A manual job: it runs once approved, then the jobs that wait for it.</p></form>"
        );
    }
    // What its steps consumed on their machine.
    if let Some(usage) = &job.usage {
        body.push_str("<h2>Resources</h2><ul class=\"stats\">");
        stat(&mut body, "", &cpu_time(usage.cpu_ms), "CPU time");
        if let (Some(started), Some(ended)) = (job.started, job.ended) {
            let wall = ended
                .duration_since(started)
                .unwrap_or_default()
                .as_millis();
            if wall > 0 {
                let cpus = usage.cpu_ms as f64 / wall as f64;
                stat(
                    &mut body,
                    "",
                    &format!("{cpus:.2}"),
                    "CPUs busy, on average",
                );
            }
        }
        stat(&mut body, "", &size(usage.memory), "peak memory");
        if let Some(disk) = usage.disk {
            stat(&mut body, "", &size(disk), "workspace at the end");
        }
        if let (Some(received), Some(sent)) = (usage.received, usage.sent) {
            stat(&mut body, "", &size(received), "received from the network");
            stat(&mut body, "", &size(sent), "sent to it");
        }
        body.push_str("</ul>");
    }
    body.push_str(&built_with(job));
    body.push_str(&built_again(crate::rebuild::of(&inner, p)[index].as_ref()));
    if !job.tests.is_empty() {
        let s = job.tests.summary();
        let _ = write!(
            body,
            "<h2>Tests</h2><div class=\"card\"><div class=\"row\"><span class=\"name\">{}</span>",
            plural(job.tests.len(), "test")
        );
        badge(&mut body, ("ok", &format!("{} passed", s.passed)));
        if s.failed > 0 {
            badge(&mut body, ("bad", &format!("{} failed", s.failed)));
        }
        if s.skipped > 0 {
            badge(&mut body, ("off", &format!("{} skipped", s.skipped)));
        }
        body.push_str("</div><ul class=\"files\">");
        failures(&mut body, job.tests.failed());
        body.push_str("</ul></div>");
    }
    if let Some(coverage) = &job.coverage {
        covered(&mut body, &coverage.open());
    }
    if let Some(found) = &job.findings {
        analysis(&mut body, found);
    }
    if let Some(mutants) = &job.mutants {
        unnoticed(&mut body, mutants);
    }
    if let Some(measures) = &job.measures {
        measured(&mut body, measures);
    }
    // What its steps are given: its variables, then its secrets (their values kept back).
    let planned = &crate::given_to(&p.plan, index, &p.jobs);
    if !planned.env.is_empty() || !planned.secrets.is_empty() {
        body.push_str("<h2>Environment</h2><div class=\"card\"><dl class=\"env\">");
        for (name, value) in &planned.env {
            let _ = write!(body, "<dt>{}</dt><dd>{}</dd>", esc(name), esc(value));
        }
        for name in &planned.secrets {
            let _ = write!(
                body,
                "<dt>{}</dt><dd class=\"meta\">secret, masked in the log</dd>",
                esc(name)
            );
        }
        body.push_str("</dl></div>");
    }
    if !job.outputs.is_empty() {
        body.push_str("<h2>Given to the jobs after it</h2><div class=\"card\"><dl class=\"env\">");
        for (name, value) in &job.outputs {
            let _ = write!(body, "<dt>{}</dt><dd>{}</dd>", esc(name), esc(value));
        }
        body.push_str("</dl></div>");
    }
    // The runs of this job in the pipelines of the same name of the repository.
    let runs = crate::runs(&inner.pipelines, p, index);
    if runs.len() > 1 {
        body.push_str("<h2>History</h2><ul class=\"list\">");
        for run in &runs {
            let mut meta = Vec::new();
            if let Some(branch) = &run.branch {
                meta.push(format!("branch {}", esc(branch)));
            }
            if let (Some(started), Some(ended)) = (run.started_at, run.ended_at) {
                meta.push(took(Duration::from_millis(ended.saturating_sub(started))));
            }
            if run.attempts > 1 {
                meta.push(format!("{} attempts", run.attempts));
            }
            if let Some(agent) = &run.agent {
                meta.push(format!("on {}", esc(agent)));
            }
            let (open, close) = if run.pipeline == id {
                meta.insert(0, "this run".to_owned());
                ("<li class=\"card\">".to_owned(), "</li>")
            } else {
                (
                    format!(
                        "<li><a class=\"card\" href=\"/pipelines/{}/jobs/{}\">",
                        run.pipeline, run.job
                    ),
                    "</a></li>",
                )
            };
            let _ = write!(
                body,
                "{open}<div class=\"row\"><span class=\"name\">#{}</span>",
                run.pipeline
            );
            badge(&mut body, state_badge(&run.state));
            let _ = write!(
                body,
                "</div><p class=\"meta\">{}</p>{close}",
                meta.join(" · ")
            );
        }
        body.push_str("</ul>");
    }
    if !job.artifacts.is_empty() {
        body.push_str("<h2>Artifacts</h2><ul class=\"list\">");
        for artifact in &job.artifacts {
            let _ = write!(
                body,
                "<li class=\"card\"><div class=\"row\"><span class=\"name\">{}</span><span class=\"badge ok\">{}</span></div><ul class=\"files\">",
                esc(&artifact.name),
                size(artifact.size())
            );
            for file in artifact.files.iter().take(LISTED) {
                let task = runix_runner::protocol::Task {
                    pipeline: id,
                    job: index,
                };
                let href = runix_runner::protocol::artifact_file(task, &artifact.name, &file.path)
                    .replacen("/api/v1", "", 1);
                let _ = write!(
                    body,
                    "<li><a href=\"{}\" download>{}</a> <span class=\"meta\">{} · sha256 {}</span></li>",
                    esc(&href),
                    esc(&file.path),
                    size(file.size),
                    esc(&file.sha256[..12.min(file.sha256.len())])
                );
            }
            more(&mut body, artifact.files.len());
            body.push_str("</ul></li>");
        }
        body.push_str("</ul><h2>Log</h2>");
    }
    if !body.ends_with("<h2>Log</h2>") {
        body.push_str("<h2>Log</h2>");
    }
    if log.is_empty() {
        body.push_str("<p class=\"empty\">No output yet.</p>");
    } else {
        let name = |s: Stream| match s {
            Stream::Runix => "runix",
            Stream::Stdout => "out",
            Stream::Stderr => "err",
        };
        let needle = query.q.as_deref().map(str::trim).filter(|q| !q.is_empty());
        let stream = query
            .stream
            .as_deref()
            .filter(|s| ["out", "err", "runix"].contains(s));
        // An unknown level is no level: the whole log.
        let least = query.level.as_deref().and_then(|l| Level::parse(l).ok());
        let levels: Vec<Level> = log.iter().map(crate::levels::level).collect();
        // The lines kept, numbered as in the whole log, so that a line keeps its address.
        let kept: Vec<(usize, &runix_runner::protocol::Line)> = log
            .iter()
            .enumerate()
            .filter(|(i, _)| least.is_none_or(|least| levels[*i] >= least))
            .filter(|(_, l)| stream.is_none_or(|s| s == name(l.stream)))
            .filter(|(_, l)| {
                needle.is_none_or(|n| plain(&l.text).to_lowercase().contains(&n.to_lowercase()))
            })
            .map(|(i, l)| (i + 1, l))
            .collect();
        let errors = levels.iter().filter(|&&l| l == Level::Error).count();
        let warnings = levels.iter().filter(|&&l| l == Level::Warning).count();
        let pages = kept.len().div_ceil(LOG_PAGE).max(1);
        // The last page when none is asked: the newest lines of a job that runs.
        let current = query.page.unwrap_or(pages).clamp(1, pages);
        let link = |page: usize| {
            let mut params = vec![format!("page={page}")];
            if let Some(n) = needle {
                params.push(format!("q={}", url_encode(n)));
            }
            if let Some(s) = stream {
                params.push(format!("stream={s}"));
            }
            if let Some(l) = least {
                params.push(format!("level={}", l.name()));
            }
            format!("/pipelines/{id}/jobs/{index}?{}", params.join("&amp;"))
        };
        let _ = write!(
            body,
            "<form class=\"logs\" method=\"get\" action=\"/pipelines/{id}/jobs/{index}\"><div><label for=\"q\">Search</label><input id=\"q\" name=\"q\" value=\"{}\" placeholder=\"error, test name…\"></div><div><label for=\"stream\">Stream</label><select id=\"stream\" name=\"stream\">",
            esc(needle.unwrap_or(""))
        );
        for (value, label) in [
            ("", "all"),
            ("out", "stdout"),
            ("err", "stderr"),
            ("runix", "RUNIX"),
        ] {
            let _ = write!(
                body,
                "<option value=\"{value}\"{}>{label}</option>",
                if stream.unwrap_or("") == value {
                    " selected"
                } else {
                    ""
                }
            );
        }
        body.push_str("</select></div><div><label for=\"level\">Level</label><select id=\"level\" name=\"level\">");
        for (value, label) in [
            ("", "all"),
            ("info", "no details"),
            ("warning", "warnings and errors"),
            ("error", "errors"),
        ] {
            let _ = write!(
                body,
                "<option value=\"{value}\"{}>{label}</option>",
                if least.map_or("", Level::name) == value {
                    " selected"
                } else {
                    ""
                }
            );
        }
        body.push_str("</select></div><button>Show</button></form>");
        // What the log holds, each a link to those lines alone.
        if errors + warnings > 0 {
            body.push_str("<p class=\"levels\">");
            for (count, level, one, many) in [
                (errors, "error", "error", "errors"),
                (warnings, "warning", "warning", "warnings"),
            ] {
                if count > 0 {
                    let _ = write!(
                        body,
                        "<a class=\"lv-{level}\" href=\"/pipelines/{id}/jobs/{index}?level={level}\">{count} {}</a>",
                        if count == 1 { one } else { many }
                    );
                }
            }
            body.push_str("</p>");
        }
        let _ = write!(
            body,
            "<p class=\"pages\"><span>{}</span><a href=\"/pipelines/{id}/jobs/{index}/log.txt\" download>Download the log</a><a href=\"/pipelines/{id}/jobs/{index}/log.txt?timestamps=true\" download>with timestamps</a></p>",
            {
                let mut count = if kept.len() == log.len() {
                    plural(log.len(), "line")
                } else {
                    format!("{} of {}", kept.len(), plural(log.len(), "line"))
                };
                // How it is kept, once the job ended.
                if let Some((raw, stored)) = job.log.sizes().filter(|(raw, _)| *raw > 0) {
                    let _ = write!(
                        count,
                        " · {}, kept compressed in {} ({}% saved)",
                        size(raw),
                        size(stored),
                        100u64.saturating_sub(stored * 100 / raw)
                    );
                }
                count
            }
        );
        if kept.is_empty() {
            body.push_str("<p class=\"empty\">No line matches.</p>");
        } else {
            body.push_str("<pre class=\"log\">");
            for (number, line) in kept.iter().skip((current - 1) * LOG_PAGE).take(LOG_PAGE) {
                let text = match needle {
                    Some(n) => marked(&plain(&line.text), n),
                    None => match crate::structured::object(&plain(&line.text)) {
                        // A structured line: its message, then its fields.
                        Some(fields) => {
                            let (message, rest) = crate::structured::split(&fields);
                            let mut shown = message.map_or_else(String::new, |m| {
                                format!("<span class=\"msg\">{}</span>", esc(&m))
                            });
                            for (key, value) in &rest {
                                let _ = write!(
                                    shown,
                                    "<wbr><span class=\"kv\"><span class=\"k\">{}</span>={}</span>",
                                    esc(key),
                                    esc(&crate::structured::shown(value))
                                );
                            }
                            shown
                        }
                        None => ansi(&line.text),
                    },
                };
                // When it was written: its time of day (UTC), the whole instant on hover.
                let time = line.at.map_or_else(String::new, |at| {
                    let instant = crate::instant(at);
                    format!(
                        "<time class=\"ts\" datetime=\"{instant}\" title=\"{instant}\">{}</time>",
                        &instant[11..19]
                    )
                });
                let level = match levels[number - 1] {
                    Level::Error => " lv-error",
                    Level::Warning => " lv-warning",
                    Level::Debug => " lv-debug",
                    Level::Info => "",
                };
                let _ = write!(
                    body,
                    "<span id=\"L{number}\" class=\"{}{level}\"><a class=\"ln\" href=\"#L{number}\">{number}</a>{time}{text}</span>",
                    name(line.stream)
                );
            }
            body.push_str("</pre>");
        }
        if pages > 1 {
            let first = (current - 1) * LOG_PAGE + 1;
            let last = (current * LOG_PAGE).min(kept.len());
            let _ = write!(
                body,
                "<p class=\"pages\"><span>page {current} of {pages} · lines {first}–{last}</span>"
            );
            if current > 1 {
                let _ = write!(body, "<a href=\"{}\">← earlier</a>", link(current - 1));
            }
            if current < pages {
                let _ = write!(body, "<a href=\"{}\">later →</a>", link(current + 1));
            }
            body.push_str("</p>");
        }
    }
    let running = !matches!(job.state, JobState::Done(_));
    page(StatusCode::OK, &planned.id, running, true, &body)
}

/// `?since=30d`: the period of the analytics, back from now.
#[derive(serde::Deserialize, Default)]
pub(crate) struct Period {
    #[serde(default)]
    since: Option<String>,
}

/// The periods offered, in days.
const PERIODS: [u64; 3] = [7, 30, 90];

/// A wait, to the millisecond when it is short: `250 ms`, `1.8 s`, `3m 05s`.
fn waited(d: Duration) -> String {
    cpu_time(u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The median of durations; none of none.
fn middle(durations: &[Duration]) -> Option<Duration> {
    let mut sorted = durations.to_vec();
    sorted.sort();
    sorted.get(sorted.len().saturating_sub(1) / 2).copied()
}

/// What the pipelines that started on a day did.
#[derive(Default)]
struct Day {
    passed: usize,
    failed: usize,
    /// Cancelled, hybrid, still running or waiting.
    other: usize,
    /// How long those that ended took, from their first job queued to their last done.
    took: Vec<Duration>,
    /// Of the jobs with a cache: reused, or run because it changed.
    hits: usize,
    misses: usize,
    /// How long their jobs that started waited for a machine once they could start
    /// (queued, their dependencies done; a manual job waits for a person, left out).
    waited: Vec<Duration>,
    /// How long their jobs ran on their machines, together.
    machine: Duration,
    /// Of that, the time of their steps that downloaded (a clone, a pull, the
    /// dependencies), built, tested, or did something else, read from their logs.
    download: Duration,
    build: Duration,
    test: Duration,
    rest: Duration,
    /// What their jobs consumed, as measured on their machines: CPU time, together;
    /// the most memory one held at once; the largest workspace one left. With how many
    /// jobs measured it.
    cpu_ms: u64,
    memory: u64,
    disk: u64,
    /// What they received from the network and sent, where it was measured.
    received: u64,
    sent: u64,
    measured: usize,
    /// Releases made, and published, that day.
    releases: usize,
    published: usize,
    /// Deployments that ended that day (not rollbacks, not previews), and those failed.
    deployed: usize,
    deploy_failed: usize,
    /// Rollbacks that ended that day.
    rollbacks: usize,
}

impl Day {
    fn pipelines(&self) -> usize {
        self.passed + self.failed + self.other
    }

    fn deliveries(&self) -> usize {
        self.releases + self.published + self.deployed + self.rollbacks
    }

    fn median(&self) -> Option<Duration> {
        middle(&self.took)
    }

    /// The median wait of its jobs for a machine.
    fn wait(&self) -> Option<Duration> {
        middle(&self.waited)
    }

    /// The machine time not spent downloading, building nor testing: the other
    /// steps, and the time outside the steps (preparing the job, ending it).
    fn other_time(&self) -> Duration {
        self.machine
            .saturating_sub(self.download + self.build + self.test)
            .max(self.rest)
    }

    fn hit_rate(&self) -> Option<f64> {
        let all = self.hits + self.misses;
        (all > 0).then_some(self.hits as f64 * 100.0 / all as f64)
    }
}

/// How the pipelines went, day by day over a period: how many passed and failed, how
/// long they took, how often the cache was reused, how much machine time their jobs
/// took; as charts drawn by the server, then as a table.
pub(crate) async fn analytics(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(asked): Query<Period>,
) -> Response {
    let mut inner = server.inner.lock().await;
    // A session of a token limited to some projects counts their pipelines only.
    let Some(who) = session(&server, &mut inner, &headers) else {
        return to_login();
    };
    // The agents not heard from are offline from when they were last heard from.
    inner.sweep(server.config.offline_after);
    let days = match asked.since.as_deref().filter(|s| !s.is_empty()) {
        None => 30,
        Some(text) => match runix_workflow::units::parse_duration(text) {
            Ok(seconds) if (1..=366 * 86_400).contains(&seconds) => seconds.div_ceil(86_400),
            _ => {
                return page(
                    StatusCode::BAD_REQUEST,
                    "Analytics",
                    false,
                    true,
                    &format!(
                        "<a class=\"back\" href=\"/analytics\">← Analytics</a><h1>Analytics</h1><p class=\"error\">The period `{}` is not one: 7d, 30d, 90d… a year at most.</p>",
                        esc(text)
                    ),
                );
            }
        },
    };
    let today = now_ms() / 86_400_000;
    let first = today + 1 - days;
    let mut by_day: Vec<Day> = (0..days).map(|_| Day::default()).collect();
    for p in inner
        .pipelines
        .iter()
        .filter(|p| who.covers(&p.source.repository))
    {
        let started = p
            .jobs
            .iter()
            .filter_map(|j| j.queued)
            .min()
            .unwrap_or(p.created);
        let day = crate::epoch_millis(started) / 86_400_000;
        let Some(d) = day
            .checked_sub(first)
            .and_then(|i| by_day.get_mut(i as usize))
        else {
            continue;
        };
        let outcome = crate::outcome(p);
        match outcome {
            Some(Outcome::Passed) => d.passed += 1,
            Some(Outcome::Failed) => d.failed += 1,
            _ => d.other += 1,
        }
        d.waited
            .extend(p.jobs.iter().enumerate().filter_map(|(i, j)| {
                let (started, ready) = (j.started?, crate::ready_at(p, i)?);
                Some(started.duration_since(ready).unwrap_or_default())
            }));
        if outcome.is_some_and(|o| o != Outcome::Waiting)
            && let Some(took) = crate::observe::took_time(p)
        {
            d.took.push(took);
        }
        for j in &p.jobs {
            if let (Some(started), Some(ended)) = (j.started, j.ended) {
                d.machine += ended.duration_since(started).unwrap_or_default();
            }
            if let Some(usage) = &j.usage {
                d.cpu_ms += usage.cpu_ms;
                d.memory = d.memory.max(usage.memory);
                d.disk = d.disk.max(usage.disk.unwrap_or(0));
                d.received += usage.received.unwrap_or(0);
                d.sent += usage.sent.unwrap_or(0);
                d.measured += 1;
            }
            let ended = j.ended.map(crate::epoch_millis);
            for step in j.log.steps(ended).iter() {
                let ms = Duration::from_millis(step.ms);
                match step.phase {
                    Phase::Download => d.download += ms,
                    Phase::Build => d.build += ms,
                    Phase::Test => d.test += ms,
                    Phase::Other => d.rest += ms,
                }
            }
            if let Some(note) = &j.cache {
                if note.reused.is_some() {
                    d.hits += 1;
                } else if note.miss.is_some() {
                    d.misses += 1;
                }
            }
        }
    }
    // The releases and deployments belong to every project: for whoever sees them all.
    let everything = who.projects.is_empty();
    if everything {
        let count = by_day.len();
        let on = |seconds: u64| {
            (seconds / 86_400)
                .checked_sub(first)
                .map(|i| i as usize)
                .filter(|&i| i < count)
        };
        for r in &inner.releases {
            if let Some(i) = on(r.created_at) {
                by_day[i].releases += 1;
            }
            if let Some(i) = r.published_at.and_then(on) {
                by_day[i].published += 1;
            }
        }
        for deployment in &inner.deployments {
            use runix_deploy::{DeploymentState, Kind};
            let ended = matches!(
                deployment.state,
                DeploymentState::Succeeded | DeploymentState::Failed
            );
            let Some(i) = deployment.finished_at.filter(|_| ended).and_then(on) else {
                continue;
            };
            let d = &mut by_day[i];
            match deployment.kind {
                Kind::Deploy => {
                    d.deployed += 1;
                    d.deploy_failed += usize::from(deployment.state == DeploymentState::Failed);
                }
                Kind::Rollback => d.rollbacks += 1,
                Kind::Preview | Kind::Teardown => {}
            }
        }
    }
    let date = |day: u64| crate::guard::iso8601(day * 86_400)[..10].to_owned();
    let label = |i: usize| date(first + i as u64);

    let mut body = String::from(
        "<a class=\"back\" href=\"/\">← Pipelines</a><h1>Analytics</h1><p class=\"sub\"><a href=\"/advice\">What would make them faster</a></p>",
    );
    let _ = write!(
        body,
        "<p class=\"sub\">The pipelines started from {} to {}, day by day.</p><p class=\"levels\">",
        date(first),
        date(today)
    );
    for period in PERIODS {
        if period == days {
            let _ = write!(body, "<b class=\"pill\">{period} days</b>");
        } else {
            let _ = write!(
                body,
                "<a class=\"pill\" href=\"/analytics?since={period}d\">{period} days</a>"
            );
        }
    }
    body.push_str("</p>");

    // The period in all.
    let all = by_day.iter().fold(Day::default(), |mut all, d| {
        all.passed += d.passed;
        all.failed += d.failed;
        all.other += d.other;
        all.took.extend(&d.took);
        all.waited.extend(&d.waited);
        all.hits += d.hits;
        all.misses += d.misses;
        all.machine += d.machine;
        all.download += d.download;
        all.build += d.build;
        all.test += d.test;
        all.rest += d.rest;
        all.cpu_ms += d.cpu_ms;
        all.memory = all.memory.max(d.memory);
        all.disk = all.disk.max(d.disk);
        all.received += d.received;
        all.sent += d.sent;
        all.measured += d.measured;
        all.releases += d.releases;
        all.published += d.published;
        all.deployed += d.deployed;
        all.deploy_failed += d.deploy_failed;
        all.rollbacks += d.rollbacks;
        all
    });
    let delivery = if everything {
        delivery(&by_day, &all, &label)
    } else {
        String::new()
    };
    // The runners serve every project too.
    let runners = if everything {
        runners(&inner.agents, &inner.pipelines, first, now_ms(), &label)
    } else {
        String::new()
    };
    drop(inner);
    if all.pipelines() == 0 {
        body.push_str("<p class=\"empty\">No pipeline started in this period.</p>");
        body.push_str(&runners);
        body.push_str(&delivery);
        return page(StatusCode::OK, "Analytics", false, true, &body);
    }
    body.push_str("<ul class=\"stats\">");
    stat(&mut body, "", &all.pipelines().to_string(), "pipelines");
    let rate = (all.passed * 100)
        .checked_div(all.passed + all.failed)
        .map_or_else(|| "–".to_owned(), |r| format!("{r}%"));
    stat(&mut body, "", &rate, "success rate (passed or failed)");
    stat(
        &mut body,
        "",
        &all.median().map_or_else(|| "–".to_owned(), took),
        "median time of a pipeline",
    );
    stat(
        &mut body,
        "",
        &all.wait().map_or_else(|| "–".to_owned(), waited),
        "median wait for a machine",
    );
    stat(
        &mut body,
        "",
        &all.hit_rate()
            .map_or_else(|| "–".to_owned(), |r| format!("{r:.0}%")),
        "of the cached jobs reused",
    );
    body.push_str("</ul>");

    body.push_str("<h2>Pipelines</h2>");
    let most = by_day.iter().map(Day::pipelines).max().unwrap_or(0).max(1);
    chart(
        &mut body,
        "Pipelines a day, passed and failed",
        &most.to_string(),
        &by_day
            .iter()
            .enumerate()
            .map(|(i, d)| {
                (
                    format!(
                        "{}: {} passed, {} failed, {} other",
                        label(i),
                        d.passed,
                        d.failed,
                        d.other
                    ),
                    vec![
                        ("ok", d.passed as f64 / most as f64),
                        ("bad", d.failed as f64 / most as f64),
                        ("other", d.other as f64 / most as f64),
                    ],
                )
            })
            .collect::<Vec<_>>(),
        (&label(0), &label(by_day.len() - 1)),
    );
    body.push_str("<p class=\"legend\"><span><i class=\"key ok\"></i>passed</span><span><i class=\"key bad\"></i>failed</span><span><i class=\"key other\"></i>cancelled, hybrid or not ended</span></p>");

    body.push_str("<h2>Median time of a pipeline</h2>");
    let longest = by_day
        .iter()
        .filter_map(Day::median)
        .max()
        .unwrap_or_default();
    let scale = longest.as_secs_f64().max(1.0);
    chart(
        &mut body,
        "Median time of a pipeline, a day",
        &took(longest),
        &by_day
            .iter()
            .enumerate()
            .map(|(i, d)| {
                let median = d.median();
                (
                    format!(
                        "{}: {}",
                        label(i),
                        median.map_or_else(|| "no pipeline ended".to_owned(), took)
                    ),
                    vec![("one", median.map_or(0.0, |m| m.as_secs_f64() / scale))],
                )
            })
            .collect::<Vec<_>>(),
        (&label(0), &label(by_day.len() - 1)),
    );

    body.push_str("<h2>Waiting for a machine</h2>");
    let longest = by_day
        .iter()
        .filter_map(Day::wait)
        .max()
        .unwrap_or_default();
    let scale = longest.as_secs_f64().max(0.001);
    chart(
        &mut body,
        "Median time a job waited for a machine once it could start, a day",
        &waited(longest),
        &by_day
            .iter()
            .enumerate()
            .map(|(i, d)| {
                let wait = d.wait();
                (
                    format!(
                        "{}: {}",
                        label(i),
                        wait.map_or_else(
                            || "no job started".to_owned(),
                            |w| format!(
                                "{} ({} started)",
                                waited(w),
                                plural(d.waited.len(), "job")
                            )
                        )
                    ),
                    vec![("wait", wait.map_or(0.0, |w| w.as_secs_f64() / scale))],
                )
            })
            .collect::<Vec<_>>(),
        (&label(0), &label(by_day.len() - 1)),
    );

    body.push_str("<h2>Cache</h2>");
    if all.hits + all.misses == 0 {
        body.push_str("<p class=\"empty\">No job with a cache (<code>cache:</code> in its workflow) ran in this period.</p>");
    } else {
        chart(
            &mut body,
            "Share of the cached jobs reused, a day",
            "100%",
            &by_day
                .iter()
                .enumerate()
                .map(|(i, d)| {
                    (
                        format!(
                            "{}: {}",
                            label(i),
                            d.hit_rate().map_or_else(
                                || "no cached job".to_owned(),
                                |r| format!("{r:.0}% reused ({} of {})", d.hits, d.hits + d.misses)
                            )
                        ),
                        vec![("reused", d.hit_rate().unwrap_or(0.0) / 100.0)],
                    )
                })
                .collect::<Vec<_>>(),
            (&label(0), &label(by_day.len() - 1)),
        );
    }

    body.push_str("<h2>Machine time</h2>");
    // The steps are dated by the machines, the jobs by the server: the bars hold either.
    let busiest = by_day
        .iter()
        .map(|d| {
            d.machine
                .max(d.download + d.build + d.test + d.other_time())
        })
        .max()
        .unwrap_or_default();
    let scale = busiest.as_secs_f64().max(1.0);
    chart(
        &mut body,
        "Time the jobs ran on the machines, a day, by what their steps did",
        &took(busiest),
        &by_day
            .iter()
            .enumerate()
            .map(|(i, d)| {
                let other = d.other_time();
                (
                    format!(
                        "{}: {} of machine time: {} downloading, {} building, {} testing, {} other",
                        label(i),
                        took(d.machine),
                        took(d.download),
                        took(d.build),
                        took(d.test),
                        took(other)
                    ),
                    vec![
                        ("download", d.download.as_secs_f64() / scale),
                        ("build", d.build.as_secs_f64() / scale),
                        ("test", d.test.as_secs_f64() / scale),
                        ("other", other.as_secs_f64() / scale),
                    ],
                )
            })
            .collect::<Vec<_>>(),
        (&label(0), &label(by_day.len() - 1)),
    );
    body.push_str("<p class=\"legend\"><span><i class=\"key download\"></i>downloading</span><span><i class=\"key build\"></i>building</span><span><i class=\"key test\"></i>testing</span><span><i class=\"key other\"></i>other</span></p>");

    body.push_str("<h2>Resources</h2>");
    if all.measured == 0 {
        body.push_str("<p class=\"empty\">No job measured what it consumed in this period (an agent measures the jobs it runs).</p>");
    } else {
        body.push_str("<ul class=\"stats\">");
        stat(&mut body, "", &cpu_time(all.cpu_ms), "CPU time of the jobs");
        stat(&mut body, "", &size(all.memory), "most memory a job held");
        if all.disk > 0 {
            stat(
                &mut body,
                "",
                &size(all.disk),
                "largest workspace a job left",
            );
        }
        if all.received + all.sent > 0 {
            stat(
                &mut body,
                "",
                &format!("{} · {}", size(all.received), size(all.sent)),
                "received and sent on the network",
            );
        }
        body.push_str("</ul>");
        let most = by_day.iter().map(|d| d.cpu_ms).max().unwrap_or(0).max(1);
        chart(
            &mut body,
            "CPU time of the jobs, a day",
            &cpu_time(most),
            &by_day
                .iter()
                .enumerate()
                .map(|(i, d)| {
                    (
                        if d.measured == 0 {
                            format!("{}: no job measured", label(i))
                        } else {
                            format!(
                                "{}: {} of CPU time, {} measured",
                                label(i),
                                cpu_time(d.cpu_ms),
                                plural(d.measured, "job")
                            )
                        },
                        vec![("cpu", d.cpu_ms as f64 / most as f64)],
                    )
                })
                .collect::<Vec<_>>(),
            (&label(0), &label(by_day.len() - 1)),
        );
        let most = by_day.iter().map(|d| d.memory).max().unwrap_or(0).max(1);
        chart(
            &mut body,
            "Most memory a job held, a day",
            &size(most),
            &by_day
                .iter()
                .enumerate()
                .map(|(i, d)| {
                    (
                        if d.measured == 0 {
                            format!("{}: no job measured", label(i))
                        } else {
                            format!("{}: {} at most", label(i), size(d.memory))
                        },
                        vec![("memory", d.memory as f64 / most as f64)],
                    )
                })
                .collect::<Vec<_>>(),
            (&label(0), &label(by_day.len() - 1)),
        );
    }

    body.push_str(&runners);
    body.push_str(&delivery);

    // The same, as figures: the days that had pipelines, the latest first.
    body.push_str("<h2>Day by day</h2><div class=\"scroll\"><table class=\"figs\"><thead><tr><th>Day</th><th>Pipelines</th><th>Passed</th><th>Failed</th><th>Median</th><th>Waited</th><th>Cache reused</th><th>Machine time</th><th>Downloading</th><th>Building</th><th>Testing</th><th>CPU time</th><th>Peak memory</th></tr></thead><tbody>");
    for (i, d) in by_day
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, d)| d.pipelines() > 0)
    {
        let _ = write!(
            body,
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            label(i),
            d.pipelines(),
            d.passed,
            d.failed,
            d.median().map_or_else(|| "–".to_owned(), took),
            d.wait().map_or_else(|| "–".to_owned(), waited),
            d.hit_rate()
                .map_or_else(|| "–".to_owned(), |r| format!("{r:.0}%")),
            took(d.machine),
            took(d.download),
            took(d.build),
            took(d.test),
            if d.measured == 0 {
                "–".to_owned()
            } else {
                cpu_time(d.cpu_ms)
            },
            if d.measured == 0 {
                "–".to_owned()
            } else {
                size(d.memory)
            }
        );
    }
    body.push_str("</tbody></table></div>");
    page(StatusCode::OK, "Analytics", false, true, &body)
}

/// How available the runners were over the period (the share of it they were online)
/// and how much of their capacity their jobs used (the time their jobs ran, over the
/// time they were online times how many jobs they run at once): day by day, then runner
/// by runner.
fn runners(
    agents: &[crate::Agent],
    pipelines: &[crate::Pipeline],
    first: u64,
    now: u64,
    label: &dyn Fn(usize) -> String,
) -> String {
    use runix_runner::analytics::overlap;
    let mut body = String::from("<h2>Runners</h2>");
    if agents.is_empty() {
        body.push_str("<p class=\"empty\">No runner registered.</p>");
        return body;
    }
    let from = first * 86_400_000;
    let days = (now / 86_400_000 + 1).saturating_sub(first) as usize;
    // Runner by runner: the periods it was online, those its jobs ran.
    type Periods = Vec<(u64, u64)>;
    let runners: Vec<(&crate::Agent, Periods, Periods)> = agents
        .iter()
        .map(|a| {
            let ran = pipelines
                .iter()
                .flat_map(|p| &p.jobs)
                .filter(|j| j.agent_id.as_deref() == Some(a.id.as_str()))
                .filter_map(|j| {
                    let started = crate::epoch_millis(j.started?);
                    Some((
                        started,
                        j.ended.map_or(now, crate::epoch_millis).max(started),
                    ))
                })
                .collect();
            (a, a.online_periods(now), ran)
        })
        .collect();
    // In a window: the capacity online (milliseconds a job could run) and the time jobs ran.
    let used = |from: u64, to: u64| {
        runners
            .iter()
            .fold((0u64, 0u64), |(capacity, busy), (a, online, ran)| {
                (
                    capacity + overlap(online, from, to) * a.capacity as u64,
                    busy + overlap(ran, from, to),
                )
            })
    };
    let share = |part: u64, whole: u64| {
        (whole > 0).then(|| (part as f64 * 100.0 / whole as f64).min(100.0))
    };
    let percent = |p: Option<f64>| p.map_or_else(|| "–".to_owned(), |p| format!("{p:.0}%"));
    let window = now.saturating_sub(from);
    let online: u64 = runners.iter().map(|(_, o, _)| overlap(o, from, now)).sum();
    let (capacity, busy) = used(from, now);
    body.push_str("<ul class=\"stats\">");
    stat(&mut body, "", &runners.len().to_string(), "runners");
    stat(
        &mut body,
        "",
        &percent(share(online, window * runners.len() as u64)),
        "of the period they were online",
    );
    stat(
        &mut body,
        "",
        &percent(share(busy, capacity)),
        "of their capacity online their jobs used",
    );
    body.push_str("</ul>");
    chart(
        &mut body,
        "Share of the capacity of the runners online their jobs used, a day",
        "100%",
        &(0..days)
            .map(|i| {
                let start = (first + i as u64) * 86_400_000;
                let (capacity, busy) = used(start, (start + 86_400_000).min(now));
                let used = share(busy, capacity);
                (
                    match used {
                        None => format!("{}: no runner online", label(i)),
                        Some(p) => format!(
                            "{}: {p:.0}% used ({} of jobs for {} of capacity online)",
                            label(i),
                            took(Duration::from_millis(busy)),
                            took(Duration::from_millis(capacity))
                        ),
                    },
                    vec![("used", used.unwrap_or(0.0) / 100.0)],
                )
            })
            .collect::<Vec<_>>(),
        (&label(0), &label(days.saturating_sub(1))),
    );
    body.push_str("<div class=\"scroll\"><table class=\"figs\"><thead><tr><th>Runner</th><th>Machine</th><th>At once</th><th>Online</th><th>Capacity used</th><th>Jobs</th><th>Now</th></tr></thead><tbody>");
    for (a, online, ran) in &runners {
        let up = overlap(online, from, now);
        let m = &a.profile.machine;
        let _ = write!(
            body,
            "<tr><td>{}</td><td>{} {}</td><td>{}</td><td>{} · {}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            esc(&a.name),
            esc(&m.platform),
            esc(&m.architecture),
            a.capacity,
            took(Duration::from_millis(up)),
            percent(share(up, window)),
            percent(share(overlap(ran, from, now), up * a.capacity as u64)),
            ran.iter().filter(|&&(started, _)| started >= from).count(),
            if a.online { "online" } else { "offline" }
        );
    }
    body.push_str("</tbody></table></div>");
    body
}

/// How often the team delivered, day by day: the releases made (and published), the
/// deployments (and those that failed), the rollbacks; then as a table.
fn delivery(by_day: &[Day], all: &Day, label: &dyn Fn(usize) -> String) -> String {
    let mut body = String::from("<h2>Delivery</h2>");
    if all.deliveries() == 0 {
        body.push_str("<p class=\"empty\">No release nor deployment in this period.</p>");
        return body;
    }
    let share = |part: usize, whole: usize| {
        (part * 100)
            .checked_div(whole)
            .map_or_else(|| "–".to_owned(), |r| format!("{r}%"))
    };
    body.push_str("<ul class=\"stats\">");
    stat(
        &mut body,
        "",
        &format!("{} ({} published)", all.releases, all.published),
        "releases made",
    );
    stat(&mut body, "", &all.deployed.to_string(), "deployments");
    stat(
        &mut body,
        "",
        &share(all.deploy_failed, all.deployed),
        "of the deployments failed",
    );
    stat(
        &mut body,
        "",
        &share(all.rollbacks, all.deployed),
        "rollbacks for a deployment",
    );
    body.push_str("</ul>");
    let ends = (label(0), label(by_day.len() - 1));
    let most = by_day.iter().map(|d| d.releases).max().unwrap_or(0).max(1);
    chart(
        &mut body,
        "Releases made a day",
        &most.to_string(),
        &by_day
            .iter()
            .enumerate()
            .map(|(i, d)| {
                (
                    format!(
                        "{}: {} made, {} published",
                        label(i),
                        d.releases,
                        d.published
                    ),
                    vec![("release", d.releases as f64 / most as f64)],
                )
            })
            .collect::<Vec<_>>(),
        (&ends.0, &ends.1),
    );
    let most = by_day
        .iter()
        .map(|d| d.deployed + d.rollbacks)
        .max()
        .unwrap_or(0)
        .max(1);
    chart(
        &mut body,
        "Deployments a day, failed ones and rollbacks",
        &most.to_string(),
        &by_day
            .iter()
            .enumerate()
            .map(|(i, d)| {
                (
                    format!(
                        "{}: {} deployed, {} failed, {} rolled back",
                        label(i),
                        d.deployed - d.deploy_failed,
                        d.deploy_failed,
                        d.rollbacks
                    ),
                    vec![
                        ("ok", (d.deployed - d.deploy_failed) as f64 / most as f64),
                        ("bad", d.deploy_failed as f64 / most as f64),
                        ("rollback", d.rollbacks as f64 / most as f64),
                    ],
                )
            })
            .collect::<Vec<_>>(),
        (&ends.0, &ends.1),
    );
    body.push_str("<p class=\"legend\"><span><i class=\"key ok\"></i>deployed</span><span><i class=\"key bad\"></i>failed</span><span><i class=\"key rollback\"></i>rolled back</span></p>");
    body.push_str("<div class=\"scroll\"><table class=\"figs\"><thead><tr><th>Day</th><th>Releases</th><th>Published</th><th>Deployments</th><th>Failed</th><th>Rollbacks</th></tr></thead><tbody>");
    for (i, d) in by_day
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, d)| d.deliveries() > 0)
    {
        let _ = write!(
            body,
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            label(i),
            d.releases,
            d.published,
            d.deployed,
            d.deploy_failed,
            d.rollbacks
        );
    }
    body.push_str("</tbody></table></div>");
    body
}

/// A bar a day, drawn by the server in SVG: each bar its parts (a class and a share of
/// the height, from the bottom), each day its figures in a tooltip; the highest value
/// on top, the first and last days below.
fn chart(
    out: &mut String,
    what: &str,
    top: &str,
    days: &[(String, Vec<(&str, f64)>)],
    ends: (&str, &str),
) {
    // In units of the drawing: 10 a day, 100 high; stretched to the width of the page.
    const WIDE: f64 = 10.0;
    const HIGH: f64 = 100.0;
    const GAP: f64 = 1.5;
    let width = days.len() as f64 * WIDE;
    let _ = write!(
        out,
        "<figure class=\"chart\"><figcaption>{}</figcaption><div class=\"axis\"><span>{}</span></div><svg viewBox=\"0 0 {width} {HIGH}\" preserveAspectRatio=\"none\" role=\"img\" aria-label=\"{}\"><line class=\"grid\" x1=\"0\" y1=\"50\" x2=\"{width}\" y2=\"50\"/>",
        esc(what),
        esc(top),
        esc(what)
    );
    for (i, (title, parts)) in days.iter().enumerate() {
        let x = i as f64 * WIDE;
        let _ = write!(
            out,
            "<g><title>{}</title><rect class=\"hit\" x=\"{x}\" y=\"0\" width=\"{WIDE}\" height=\"{HIGH}\"/>",
            esc(title)
        );
        let mut bottom = HIGH;
        for (class, share) in parts.iter().filter(|(_, s)| *s > 0.0) {
            let height = (share * HIGH).max(1.0);
            let y = bottom - height;
            let _ = write!(
                out,
                "<rect class=\"{class}\" x=\"{:.1}\" y=\"{y:.2}\" width=\"{:.1}\" height=\"{:.2}\"/>",
                x + WIDE * 0.15,
                WIDE * 0.7,
                // A gap between the parts of a bar.
                (height - GAP).max(0.5)
            );
            bottom = y;
        }
        out.push_str("</g>");
    }
    let _ = write!(
        out,
        "<line class=\"base\" x1=\"0\" y1=\"{HIGH}\" x2=\"{width}\" y2=\"{HIGH}\"/></svg><div class=\"axis\"><span>{}</span><span>{}</span></div></figure>",
        esc(ends.0),
        esc(ends.1)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_an_analysis_found_is_shown_and_never_run() {
        let text = r#"{"version":"2.1.0","runs":[{"tool":{"driver":{"name":"<b>Lint</b>"}},"results":[
            {"ruleId":"r1","level":"error","message":{"text":"<script>alert(1)</script>"},
             "locations":[{"physicalLocation":{"artifactLocation":{"uri":"a.sh"},"region":{"startLine":2}}}]},
            {"ruleId":"<i>","message":{"text":"no place"}}]}]}"#;
        let found = runix_tests::sarif::parse(text, &[]).unwrap();
        let mut body = String::new();
        super::analysis(&mut body, &found);
        assert!(
            body.contains("1 high") && body.contains("1 medium"),
            "{body}"
        );
        assert!(body.contains("a.sh:2</span>"), "{body}");
        assert!(body.contains("&lt;script&gt;"), "{body}");
        for raw in ["<script", "<b>", "<i>"] {
            assert!(!body.contains(raw), "{raw}: {body}");
        }
    }

    #[test]
    fn a_list_cut_says_how_many_more() {
        let test = |i: usize| runix_tests::TestCase {
            flaky: None,
            tried_again: false,
            suite: String::new(),
            name: format!("<{i}>"),
            outcome: match i % 2 {
                0 => runix_tests::Outcome::Failed,
                _ => runix_tests::Outcome::Passed,
            },
            duration: std::time::Duration::ZERO,
            message: None,
            file: None,
        };
        let listed = |tests: usize| {
            let mut body = String::new();
            failures(&mut body, &(0..tests).map(test).collect::<Vec<_>>());
            (body.matches("class=\"name\"").count(), body)
        };
        let (shown, body) = listed(LISTED * 2);
        assert_eq!(shown, LISTED);
        assert!(body.contains("&lt;998&gt;") && !body.contains("more"));
        let (shown, body) = listed(LISTED * 2 + 40);
        assert_eq!(shown, LISTED);
        assert!(body.ends_with("<li class=\"meta\">and 20 more</li>"));
    }

    #[test]
    fn the_lines_no_test_ran_are_shown_the_most_first() {
        let report = "SF:a.rs\nDA:1,1\nDA:2,0\nend_of_record\nSF:<b>.rs\nDA:1,0\nDA:2,0\nDA:5,3\nDA:9,0\nend_of_record\nSF:all.rs\nDA:1,1\nend_of_record\n";
        let coverage = runix_tests::coverage::parse(report).unwrap();
        let mut body = String::new();
        super::covered(&mut body, &coverage);
        let at = |text: &str| body.find(text).unwrap_or_else(|| panic!("{text}: {body}"));
        at("42.9% of the lines (3 of 7)");
        at("3 of 4 lines not run: 1–2, 9<");
        at("1 of 2 lines not run: 2<");
        assert!(at("&lt;b&gt;.rs") < at("a.rs</span>"), "{body}");
        assert!(!body.contains("<b>") && !body.contains("all.rs"), "{body}");
    }

    #[test]
    fn the_mutants_no_test_noticed_are_shown_and_never_run() {
        let text = r#"{"outcomes":[
            {"scenario":{"Mutant":{"name":"a.rs:3:5: replace <b> with <script>","file":"a.rs","span":{"start":{"line":3}}}},"summary":"MissedMutant"},
            {"scenario":{"Mutant":{"name":"a.rs:9:1: x","file":"a.rs"}},"summary":"CaughtMutant"}]}"#;
        let mutants = runix_tests::mutants::parse(text, &[]).unwrap();
        let mut body = String::new();
        super::unnoticed(&mut body, &mutants);
        for told in [
            "1 noticed",
            "1 not noticed",
            "a.rs:3</span>",
            "(50.0 %)",
            "&lt;b&gt;",
        ] {
            assert!(body.contains(told), "{told}: {body}");
        }
        assert!(!body.contains("<script") && !body.contains("<b>"), "{body}");
    }

    #[test]
    fn what_a_job_measured_is_shown_the_worst_first_and_never_run() {
        use runix_tests::measures;
        let report = r#"[{"name":"<script>a","value":120},{"name":"b","value":300},{"name":"c","value":90},{"name":"new","value":1}]"#;
        let mut found = measures::parse(report, &[]).unwrap();
        let before = r#"[{"name":"<script>a","value":100},{"name":"b","value":100},{"name":"c","value":100}]"#;
        found.against(&measures::parse(before, &[]).unwrap().list);
        let mut body = String::new();
        super::measured(&mut body, &found);
        let at = |text: &str| body.find(text).unwrap_or_else(|| panic!("{text}: {body}"));
        assert!(at(">b</span>") < at("&lt;script&gt;a</span>"), "{body}");
        assert!(at("&lt;script&gt;a</span>") < at(">c</span>"), "{body}");
        assert!(at(">c</span>") < at(">new</span>"), "{body}");
        at("300, was 100 (+200.0 %)");
        assert_eq!(body.matches(">worse<").count(), 2, "{body}");
        assert_eq!(body.matches(">better<").count(), 1, "{body}");
        assert!(!body.contains("<script"), "{body}");
    }

    #[test]
    fn text_is_escaped() {
        assert_eq!(
            esc("<script>alert('x') & \"y\"</script>"),
            "&lt;script&gt;alert(&#39;x&#39;) &amp; &quot;y&quot;&lt;/script&gt;"
        );
    }

    #[test]
    fn ansi_colours_become_classes_and_other_sequences_go() {
        assert_eq!(
            ansi("\u{1b}[1;31merror\u{1b}[0m: <bad>"),
            "<span class=\"f1 a-b\">error</span>: &lt;bad&gt;"
        );
        // Bright, 256 colours among the first 16, a background, a true colour left out.
        assert_eq!(
            ansi(
                "\u{1b}[92mok\u{1b}[39m \u{1b}[38;5;4mblue\u{1b}[0m \u{1b}[44mbg\u{1b}[49m \u{1b}[38;2;1;2;3mrgb"
            ),
            "<span class=\"f10\">ok</span> <span class=\"f4\">blue</span> <span class=\"g4\">bg</span> rgb"
        );
        // A cursor move, a title (OSC) and a lone reset are left out.
        assert_eq!(ansi("\u{1b}[2K\u{1b}]0;title\u{7}done\u{1b}[m"), "done");
        assert_eq!(
            plain("\u{1b}[1;31merror\u{1b}[0m \u{1b}]8;;http://x\u{1b}\\link"),
            "error link"
        );
    }

    #[test]
    fn a_search_is_marked_whatever_its_case() {
        assert_eq!(
            marked("Error: an ERROR <here>", "error"),
            "<mark>Error</mark>: an <mark>ERROR</mark> &lt;here&gt;"
        );
        assert_eq!(marked("nothing", "error"), "nothing");
        assert_eq!(url_encode("a b&c/é"), "a%20b%26c%2F%C3%A9");
    }

    #[test]
    fn the_session_cookie_is_found_among_others() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("a=1; runix_session=abc; b=2"),
        );
        assert_eq!(cookie(&headers), Some("abc"));
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("runix_sessionx=no"),
        );
        assert_eq!(cookie(&headers), None);
    }
}
