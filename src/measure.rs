//! Mesures Prometheus. Les noms sont ceux que lit le tableau de bord « App » de Grafana.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::Router;
use axum::extract::{MatchedPath, Request};
use axum::http::{Method, header};
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::get;
use metrics::{counter, histogram};
use metrics_exporter_prometheus::{Matcher, PrometheusBuilder, PrometheusHandle};
use tokio::net::TcpListener;

const REQUESTS: &str = "http_requests_total";
const DURATION: &str = "http_request_duration_seconds";
const BUCKETS: [f64; 11] = [0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0];
const OTHER: &str = "autre";

/// Port réservé aux mesures, donné par l'agent si deploy.toml les active.
pub fn port() -> Result<Option<u16>> {
    match std::env::var("METRICS_PORT") {
        Ok(text) => text.parse().map(Some).with_context(|| format!("METRICS_PORT invalide : {text}")),
        Err(_) => Ok(None),
    }
}

pub fn install() -> Result<PrometheusHandle> {
    let handle = PrometheusBuilder::new()
        .set_buckets_for_metric(Matcher::Full(DURATION.into()), &BUCKETS)?
        .install_recorder()
        .context("mesures déjà installées par l'app")?;
    let upkeep = handle.clone();
    // Sans lecture par Prometheus, les durées s'accumuleraient en mémoire.
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            upkeep.run_upkeep();
        }
    });
    Ok(handle)
}

/// Un port à part : Traefik ne connaît que celui de l'app, donc rien n'est visible du web.
pub async fn serve(
    listener: TcpListener,
    handle: PrometheusHandle,
    before: impl Fn() + Clone + Send + Sync + 'static,
) {
    let page = move || async move {
        before();
        ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], handle.render())
    };
    if let Err(error) = axum::serve(listener, Router::new().route("/metrics", get(page))).await {
        tracing::error!("mesures arrêtées : {error}");
    }
}

/// Compte et chronomètre chaque requête, sous le modèle de sa route et jamais sous son adresse réelle.
pub async fn track(request: Request, next: Next) -> Response {
    let method = method(request.method());
    let route =
        request.extensions().get::<MatchedPath>().map_or(OTHER, |path| route(path.as_str())).to_owned();
    let start = Instant::now();
    let response = next.run(request).await;
    histogram!(DURATION, "method" => method, "route" => route.clone()).record(start.elapsed().as_secs_f64());
    let status = response.status().as_u16().to_string();
    counter!(REQUESTS, "method" => method, "route" => route, "status" => status).increment(1);
    response
}

/// `nest_service` ajoute au modèle un paramètre interne à axum.
fn route(path: &str) -> &str {
    match path.split_once("/{*__private") {
        Some(("", _)) => "/",
        Some((start, _)) => start,
        None => path,
    }
}

/// Un visiteur peut inventer des méthodes : chacune créerait une série de mesures.
fn method(method: &Method) -> &'static str {
    match *method {
        Method::GET => "GET",
        Method::HEAD => "HEAD",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::PATCH => "PATCH",
        Method::DELETE => "DELETE",
        Method::OPTIONS => "OPTIONS",
        _ => OTHER,
    }
}
