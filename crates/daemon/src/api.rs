use crate::engine::EngineRuntime;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use eay_scraper_core::pipeline::StorageSink;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;
use metrics_exporter_prometheus::PrometheusHandle;
use tracing::info;

#[derive(Debug, Deserialize)]
pub struct ListArticlesQuery {
    pub provider: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct ScrapeUrlRequest {
    pub url: String,
    pub recipe_id: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub version: &'static str,
    pub total_articles: usize,
    pub loaded_recipes: usize,
}

pub fn create_router(runtime: Arc<EngineRuntime>) -> Router {
    create_router_with_metrics(runtime, None)
}

/// `metrics`: handle recorder Prometheus global; `None` = endpoint /metrics tidak dipasang
pub fn create_router_with_metrics(runtime: Arc<EngineRuntime>, metrics: Option<PrometheusHandle>) -> Router {
    let router = match metrics {
        Some(handle) => Router::new().route(
            "/metrics",
            get(move |State(rt): State<Arc<EngineRuntime>>| {
                let handle = handle.clone();
                async move { metrics_handler(rt, handle).await }
            }),
        ),
        None => Router::new(),
    };
    router
        .route("/healthz", get(|| async { "ok" }))
        .route("/readyz", get(readyz_handler))
        .route("/api/v1/proxies", get(proxies_handler))
        .route("/health", get(health_handler))
        .route("/api/v1/articles", get(list_articles_handler))
        .route("/api/v1/articles/:id", get(get_article_handler))
        .route("/api/v1/recipes", get(list_recipes_handler).post(save_recipe_handler))
        .route("/api/v1/recipes/reload", post(reload_recipes_handler))
        .route("/api/v1/scrape/url", post(scrape_url_handler))
        .route("/api/v1/scrape/provider/:id", post(scrape_provider_handler))
        .route("/api/v1/crawl", post(crawl_handler))
        .route("/api/v1/queue", get(queue_stats_handler))
        .route("/api/v1/queue/dead", get(dead_letters_handler))
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http())
        .with_state(runtime)
}

async fn health_handler(State(runtime): State<Arc<EngineRuntime>>) -> impl IntoResponse {
    let total_articles = runtime.storage().count_articles(None).await.unwrap_or(0);
    let loaded_recipes = runtime.recipes().list_recipes().await.len();

    Json(HealthResponse {
        status: "ok",
        version: "0.1.0",
        total_articles,
        loaded_recipes,
    })
}

async fn list_articles_handler(
    State(runtime): State<Arc<EngineRuntime>>,
    Query(params): Query<ListArticlesQuery>,
) -> impl IntoResponse {
    let limit = params.limit.unwrap_or(20).min(100);
    let offset = params.offset.unwrap_or(0);

    match runtime
        .storage()
        .get_articles(params.provider.as_deref(), limit, offset)
        .await
    {
        Ok(articles) => (StatusCode::OK, Json(serde_json::to_value(articles).unwrap())).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn get_article_handler(
    State(runtime): State<Arc<EngineRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match runtime.storage().get_article_by_id(&id).await {
        Ok(Some(article)) => (StatusCode::OK, Json(serde_json::to_value(article).unwrap())).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Article not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn list_recipes_handler(State(runtime): State<Arc<EngineRuntime>>) -> impl IntoResponse {
    let recipes = runtime.recipes().list_recipes().await;
    Json(recipes)
}

async fn save_recipe_handler(
    State(runtime): State<Arc<EngineRuntime>>,
    Json(recipe): Json<eay_scraper_core::recipe::Recipe>,
) -> impl IntoResponse {
    let recipe_id = recipe.id.clone();
    match runtime.recipes().add_or_update_recipe(recipe).await {
        Ok(_) => (
            StatusCode::CREATED,
            Json(serde_json::json!({
                "status": "saved",
                "recipe_id": recipe_id,
                "message": "Custom recipe successfully saved and registered"
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn reload_recipes_handler(State(runtime): State<Arc<EngineRuntime>>) -> impl IntoResponse {
    match runtime.recipes().load_all().await {
        Ok(count) => Json(serde_json::json!({ "status": "reloaded", "count": count })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn scrape_url_handler(
    State(runtime): State<Arc<EngineRuntime>>,
    Json(payload): Json<ScrapeUrlRequest>,
) -> impl IntoResponse {
    match runtime.scrape_single_url(&payload.url, payload.recipe_id.as_deref()).await {
        Ok(article) => (StatusCode::OK, Json(serde_json::to_value(article).unwrap())).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn scrape_provider_handler(
    State(runtime): State<Arc<EngineRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if runtime.recipes().get_recipe(&id).await.is_some() {
        let kind = eay_scraper_core::queue::JobKind::Provider { provider_id: id.clone() };
        match runtime.enqueue(kind).await {
            Ok(job_id) => (
                StatusCode::ACCEPTED,
                Json(serde_json::json!({
                    "status": if job_id.is_some() { "queued" } else { "already_queued" },
                    "provider": id,
                    "job_id": job_id,
                })),
            )
                .into_response(),
            Err(e) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response(),
        }
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Recipe not found" })),
        )
            .into_response()
    }
}

#[derive(Debug, Deserialize)]
pub struct CrawlRequest {
    /// Domain atau URL root, misal `example.com`
    pub target: String,
    pub max_depth: Option<u32>,
    pub max_pages: Option<usize>,
    pub recipe_id: Option<String>,
}

async fn crawl_handler(
    State(runtime): State<Arc<EngineRuntime>>,
    Json(req): Json<CrawlRequest>,
) -> impl IntoResponse {
    // Crawl bisa makan menit (polite delay), jadi dijalankan worker, bukan di dalam request
    let defaults = eay_scraper_fetcher::CrawlConfig::default();
    let kind = eay_scraper_core::queue::JobKind::Crawl {
        target: req.target.clone(),
        max_depth: req.max_depth.unwrap_or(defaults.max_depth).min(5),
        max_pages: req.max_pages.unwrap_or(defaults.max_pages).clamp(1, 10_000),
        recipe_id: req.recipe_id,
    };
    match runtime.enqueue(kind).await {
        Ok(job_id) => (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({
                "status": if job_id.is_some() { "queued" } else { "already_queued" },
                "target": req.target,
                "job_id": job_id,
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn queue_stats_handler(State(runtime): State<Arc<EngineRuntime>>) -> impl IntoResponse {
    match runtime.queue().stats().await {
        Ok(stats) => Json(serde_json::to_value(stats).unwrap()).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn dead_letters_handler(
    State(runtime): State<Arc<EngineRuntime>>,
    Query(params): Query<ListArticlesQuery>,
) -> impl IntoResponse {
    match runtime.queue().dead_letters(params.limit.unwrap_or(50).min(500)).await {
        Ok(jobs) => Json(serde_json::to_value(jobs).unwrap()).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

/// Pasang recorder Prometheus global. Hanya sekali per proses; panggilan kedua mengembalikan `None`.
pub fn install_metrics() -> Option<PrometheusHandle> {
    let handle = metrics_exporter_prometheus::PrometheusBuilder::new()
        .install_recorder()
        .map_err(|e| tracing::warn!("metrics recorder not installed: {e}"))
        .ok()?;
    // Upkeep wajib berkala agar histogram tidak tumbuh tanpa batas
    let h = handle.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(5));
        loop {
            tick.tick().await;
            h.run_upkeep();
        }
    });
    Some(handle)
}

async fn metrics_handler(runtime: Arc<EngineRuntime>, handle: PrometheusHandle) -> impl IntoResponse {
    // Gauge state di-refresh saat scrape, bukan di hot path
    if let Ok(q) = runtime.queue().stats().await {
        for (state, n) in [("pending", q.pending), ("leased", q.leased), ("done", q.done), ("dead", q.dead)] {
            metrics::gauge!("eay_queue_jobs", "state" => state).set(n as f64);
        }
    }
    for p in runtime.proxy_health() {
        metrics::gauge!("eay_proxy_health_score", "proxy" => p.label.clone()).set(p.score);
        metrics::gauge!("eay_proxy_healthy", "proxy" => p.label).set(if p.healthy { 1.0 } else { 0.0 });
    }
    (
        [(axum::http::header::CONTENT_TYPE, "text/plain; version=0.0.4")],
        handle.render(),
    )
}

/// Ready = storage dan antrean bisa diakses
async fn readyz_handler(State(runtime): State<Arc<EngineRuntime>>) -> impl IntoResponse {
    let storage = runtime.storage().count_articles(None).await.map(|_| ());
    let queue = runtime.queue().stats().await.map(|_| ());
    match (storage, queue) {
        (Ok(()), Ok(())) => (StatusCode::OK, Json(serde_json::json!({ "status": "ready" }))),
        (s, q) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "status": "not_ready",
                "storage": s.err().map(|e| e.to_string()),
                "queue": q.err().map(|e| e.to_string()),
            })),
        ),
    }
}

async fn proxies_handler(State(runtime): State<Arc<EngineRuntime>>) -> impl IntoResponse {
    let list: Vec<_> = runtime
        .proxy_health()
        .into_iter()
        .map(|p| serde_json::json!({
            "proxy": p.label, "healthy": p.healthy, "score": p.score,
            "successes": p.successes, "failures": p.failures,
        }))
        .collect();
    Json(list)
}

pub async fn run_server(runtime: Arc<EngineRuntime>, host: &str, port: u16) -> anyhow::Result<()> {
    let app = create_router_with_metrics(runtime, install_metrics());
    let addr = format!("{}:{}", host, port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    info!("HTTP Control Plane listening on http://{}", addr);
    axum::serve(listener, app).await?;
    Ok(())
}
