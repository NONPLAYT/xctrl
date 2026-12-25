use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderName, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::prelude::*;
use fast_qr::convert::Builder;
use fast_qr::convert::svg::SvgBuilder;
use fast_qr::{ECL, QRBuilder};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::RwLock;

use crate::config::{Config, User};
use crate::controller::{self, Controller};
use crate::detect::{self, Format};
use crate::remote;
use crate::subgen::{self, Endpoint};

const RESOLVE_RETRY: Duration = Duration::from_secs(5);
const RESOLVE_REFRESH: Duration = Duration::from_secs(300);
const UPDATE_INTERVAL_H: u32 = 1;

struct App {
    ctl: Arc<Controller>,
    env: minijinja::Environment<'static>,
    /// Node name to dial address, kept fresh by the resolver.
    addrs: RwLock<BTreeMap<String, String>>,
}

pub async fn run(cfg: Config) -> Result<()> {
    let mut env = minijinja::Environment::new();
    env.add_template("index.html", include_str!("../templates/index.html"))?;
    let addrs = cfg
        .nodes
        .iter()
        .map(|n| (n.name.clone(), n.fqdn.clone()))
        .collect();

    let ctl = Controller::new(cfg)?;
    let app = Arc::new(App {
        env,
        addrs: RwLock::new(addrs),
        ctl: ctl.clone(),
    });

    tokio::spawn(resolver(app.clone()));
    tokio::spawn(controller::run_poller(ctl));
    tokio::spawn(admin(app.clone()));

    let listen = app.ctl.cfg.serve_listen.clone();
    let router = Router::new()
        .route("/", get(teapot))
        .route("/{token}", get(subscription))
        .route("/{token}/routing", get(incy_routing))
        .with_state(app);
    let listener = tokio::net::TcpListener::bind(&listen).await?;
    eprintln!("subscriptions listening on {listen}");
    axum::serve(listener, router).await?;
    Ok(())
}

async fn teapot() -> StatusCode {
    StatusCode::IM_A_TEAPOT
}

async fn admin(app: Arc<App>) {
    let listen = app.ctl.cfg.admin_listen.clone();
    let router = Router::new()
        .route("/ledger", get(ledger))
        .route("/history", get(history))
        .route("/status", get(status))
        .route("/block", post(block))
        .route("/unblock", post(unblock))
        .route("/reset", post(reset))
        .route("/sync", post(sync_now))
        .route("/restart", post(restart))
        .route_layer(middleware::from_fn_with_state(app.clone(), auth))
        .with_state(app);
    let served = async {
        let listener = tokio::net::TcpListener::bind(&listen).await?;
        eprintln!("admin api listening on {listen}");
        axum::serve(listener, router).await
    };
    if let Err(e) = served.await {
        eprintln!("admin api on {listen}: {e:#}");
    }
}

async fn auth(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    crate::agent::check_bearer(&app.ctl.cfg.token, req, next).await
}

async fn ledger(State(app): State<Arc<App>>) -> Response {
    let cfg = &app.ctl.cfg;
    let limits: BTreeMap<&str, Option<u64>> = cfg
        .users
        .iter()
        .map(|u| (u.name.as_str(), cfg.limit_of(u)))
        .collect();
    Json(json!({
        "ledger": *app.ctl.ledger.read().await,
        "nodes": *app.ctl.nodes.read().await,
        "limits": limits,
        "next_reset": cfg.quota.next_reset(chrono::Utc::now()),
    }))
    .into_response()
}

async fn history(State(app): State<Arc<App>>) -> Response {
    Json(&*app.ctl.history.read().await).into_response()
}

async fn status(State(app): State<Arc<App>>) -> Response {
    let mut out = Vec::new();
    for node in &app.ctl.cfg.nodes {
        let up = remote::is_up(&app.ctl.client, &app.ctl.cfg, node).await;
        out.push(json!({ "node": node.name, "up": up }));
    }
    Json(out).into_response()
}

async fn block(State(app): State<Arc<App>>, user: String) -> Response {
    set_blocked(&app, &user, true).await
}

async fn unblock(State(app): State<Arc<App>>, user: String) -> Response {
    set_blocked(&app, &user, false).await
}

async fn set_blocked(app: &App, user: &str, blocked: bool) -> Response {
    match app.ctl.set_blocked(user.trim(), blocked).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, format!("{e:#}")).into_response(),
    }
}

async fn reset(State(app): State<Arc<App>>, user: String) -> Response {
    match app.ctl.reset(user.trim()).await {
        Ok(done) => Json(done).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, format!("{e:#}")).into_response(),
    }
}

async fn sync_now(State(app): State<Arc<App>>) -> Response {
    match app.ctl.cycle().await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, format!("{e:#}")).into_response(),
    }
}

/// Restarts mihomo and the agent on one node or on `all`, at the same time.
async fn restart(State(app): State<Arc<App>>, target: String) -> Response {
    let nodes: Vec<_> = app
        .ctl
        .cfg
        .nodes
        .iter()
        .filter(|n| target == "all" || n.name == target)
        .cloned()
        .collect();
    if nodes.is_empty() {
        return (StatusCode::BAD_REQUEST, format!("no such node: {target}")).into_response();
    }
    let tasks: Vec<_> = nodes
        .into_iter()
        .map(|node| {
            let app = app.clone();
            let name = node.name.clone();
            let task =
                tokio::spawn(
                    async move { remote::restart(&app.ctl.client, &app.ctl.cfg, &node).await },
                );
            (name, task)
        })
        .collect();
    let mut out = Vec::new();
    for (node, task) in tasks {
        let error = match task.await {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(format!("{e:#}")),
            Err(e) => Some(e.to_string()),
        };
        out.push(json!({ "node": node, "error": error }));
    }
    Json(out).into_response()
}

/// `?format=` pins the output for clients that do not identify themselves.
#[derive(Deserialize)]
struct SubQuery {
    format: Option<String>,
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
}

async fn subscription(
    State(app): State<Arc<App>>,
    Path(token): Path<String>,
    Query(query): Query<SubQuery>,
    headers: HeaderMap,
) -> Response {
    let cfg = &app.ctl.cfg;
    // Same reply as the root, so a wrong token reveals nothing.
    let Some(user) = cfg.user_by_token(&token) else {
        return StatusCode::IM_A_TEAPOT.into_response();
    };

    let ua = header_str(&headers, "user-agent");
    let platform = detect::platform(ua, header_str(&headers, "x-device-os")).unwrap_or_default();
    let pinned = query.format.as_deref().and_then(Format::parse);
    let browser = pinned.is_none()
        && (detect::is_browser(ua) || header_str(&headers, "accept").contains("text/html"));
    let format = pinned.unwrap_or_else(|| detect::detect(ua));
    let app_name = detect::app(ua);
    let client: &[&str] = if browser {
        &[platform]
    } else {
        &[&app_name, format.as_str(), platform]
    };

    let cut_off = app.ctl.ledger.read().await.is_cut_off(&user.name);
    let endpoints = if cut_off {
        vec![subgen::blocked_endpoint(&cfg.support_url)]
    } else {
        let addrs = app.addrs.read().await;
        subgen::build_endpoints(cfg, user, client, |node| addrs.get(node).cloned())
    };
    let sub_url = format!("https://{}/{token}", cfg.sub_domain);

    if browser {
        return dashboard(&app, user, &sub_url, &endpoints, cut_off).await;
    }

    eprintln!("sub {} -> {} (ua: {ua})", user.name, format.as_str());

    let rendered = subgen::render(cfg, format, &endpoints);
    let spent = app.ctl.spent_by(&user.name).await;
    let limit = cfg.limit_of(user).unwrap_or(0);
    let expire = user.expires.map_or(0, |d| cfg.quota.expiry(d).timestamp());
    let mut out = vec![
        (header::CONTENT_TYPE, rendered.content_type.to_string()),
        (
            HeaderName::from_static("profile-title"),
            format!(
                "base64:{}",
                BASE64_STANDARD.encode(profile_title(cfg, user, cut_off))
            ),
        ),
        (
            HeaderName::from_static("subscription-userinfo"),
            format!(
                "upload={}; download={}; total={limit}; expire={expire}",
                spent.up, spent.down
            ),
        ),
        (
            HeaderName::from_static("subscription-refill-date"),
            cfg.quota
                .next_reset(chrono::Utc::now())
                .timestamp()
                .to_string(),
        ),
        (
            HeaderName::from_static("profile-update-interval"),
            UPDATE_INTERVAL_H.to_string(),
        ),
        (
            HeaderName::from_static("support-url"),
            cfg.support_url.clone(),
        ),
    ];
    if format == Format::Incy && cfg.routing.incy.is_some() {
        out.push((
            HeaderName::from_static("autorouting"),
            format!("incy://autorouting/onadd/{sub_url}/routing"),
        ));
    }
    let extra = cfg.app_headers.get(&app_name).into_iter().flatten();
    out.extend(extra.filter_map(|(name, value)| {
        Some((HeaderName::try_from(name.as_str()).ok()?, value.clone()))
    }));
    let mut response = rendered.body.into_response();
    for (name, value) in out {
        if let Ok(value) = value.parse() {
            response.headers_mut().insert(name, value);
        }
    }
    response
}

/// The Incy autorouting profile; the client refetches it on its own schedule.
async fn incy_routing(State(app): State<Arc<App>>, Path(token): Path<String>) -> Response {
    let cfg = &app.ctl.cfg;
    match (cfg.user_by_token(&token), &cfg.routing.incy) {
        (Some(_), Some(profile)) => (
            [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
            subgen::routing::profile(profile, cfg.rendered_at),
        )
            .into_response(),
        _ => StatusCode::IM_A_TEAPOT.into_response(),
    }
}

fn profile_title(cfg: &Config, user: &User, cut_off: bool) -> String {
    let warn = if cut_off { "\u{26a0}\u{fe0f} " } else { "" };
    format!("{warn}{}", cfg.title.replace("{user}", &user.name))
}

async fn dashboard(
    app: &App,
    user: &User,
    sub_url: &str,
    endpoints: &[Endpoint],
    cut_off: bool,
) -> Response {
    let cfg = &app.ctl.cfg;
    let qr = QRBuilder::new(sub_url)
        .ecl(ECL::M)
        .build()
        .map(|code| {
            SvgBuilder::default()
                .module_color("#d8d8d8")
                .background_color("#00000000")
                .to_str(&code)
        })
        .unwrap_or_default();
    let links: Vec<_> = endpoints
        .iter()
        .map(|ep| {
            json!({
                "uri": subgen::uri(ep),
                "flag": ep.flag,
                "name": ep.name(),
                "kind": ep.kind(),
            })
        })
        .collect();

    let used = app.ctl.spent_by(&user.name).await.total();
    let limit = cfg.limit_of(user);
    let page = app.env.get_template("index.html").and_then(|t| {
        t.render(minijinja::context! {
            username => user.name,
            group => user.group,
            expires => user.expires.map(|d| d.format("%d.%m.%Y").to_string()),
            sub_url => sub_url,
            links => links,
            blocked => cut_off,
            qr => qr,
            support_url => cfg.support_url,
            used => crate::cli::human(used),
            limit => limit.map(crate::cli::human),
            percent => limit.map(|l| ((used as f64 / l as f64) * 100.0).min(100.0).round() as u64),
            next_reset => cfg.quota.render_local(cfg.quota.next_reset(chrono::Utc::now())),
        })
    });
    match page {
        Ok(html) => Html(html).into_response(),
        Err(e) => {
            eprintln!("render dashboard: {e:#}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn resolver(app: Arc<App>) {
    loop {
        let mut ok = true;
        for node in &app.ctl.cfg.nodes {
            match remote::doh_resolve(&app.ctl.client, &node.fqdn).await {
                Ok(ip) => {
                    let mut addrs = app.addrs.write().await;
                    if addrs.insert(node.name.clone(), ip.clone()).as_deref() != Some(&ip) {
                        eprintln!("resolved {} -> {ip}", node.fqdn);
                    }
                }
                Err(e) => {
                    ok = false;
                    eprintln!("resolve {}: {e:#}", node.fqdn);
                }
            }
        }
        tokio::time::sleep(if ok { RESOLVE_REFRESH } else { RESOLVE_RETRY }).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_substitutes_the_username_and_marks_a_cut_off_user() {
        let c = subgen::tests::sample_config();
        assert_eq!(profile_title(&c, &c.users[0], false), "relay for me");
        assert!(profile_title(&c, &c.users[0], true).starts_with("\u{26a0}\u{fe0f} relay"));
    }
}
