//! Démarrage et arrêt de l'app, selon ce que l'agent de déploiement attend d'elle.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use anyhow::{Context, Result};
use axum::Router;
use axum::http::StatusCode;
use axum::middleware::from_fn;
use axum::routing::get;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::oneshot;

use crate::{auth, measure};

/// `docker stop` tue le programme après dix secondes.
const DRAIN: Duration = Duration::from_secs(8);

/// Sert un routeur avec son adresse de santé, ses mesures et un arrêt propre.
pub struct Server {
    router: Router,
    address: SocketAddr,
    health: String,
    #[cfg(feature = "postgres")]
    pool: Option<sqlx::PgPool>,
}

impl Server {
    /// Écoute sur le port 8080, avec l'adresse de santé `/api/health`.
    pub fn new(router: Router) -> Self {
        Self {
            router,
            address: (Ipv4Addr::UNSPECIFIED, 8080).into(),
            health: "/api/health".into(),
            #[cfg(feature = "postgres")]
            pool: None,
        }
    }

    pub fn address(mut self, address: impl Into<SocketAddr>) -> Self {
        self.address = address.into();
        self
    }

    /// La même valeur que `health` dans deploy.toml. Le routeur ne doit pas déjà contenir cette adresse.
    pub fn health(mut self, path: &str) -> Self {
        self.health = path.into();
        self
    }

    /// L'app n'est en bonne santé que si la base répond, et l'usage des connexions est mesuré.
    #[cfg(feature = "postgres")]
    pub fn database(mut self, pool: &sqlx::PgPool) -> Self {
        self.pool = Some(pool.clone());
        self
    }

    /// Tourne jusqu'à SIGTERM ou Ctrl-C, puis laisse finir les requêtes en cours.
    pub async fn run(self) -> Result<()> {
        auth::check_dev_user()?;
        if let Some(user) = auth::dev_user() {
            tracing::warn!("sans connexion, chaque visiteur est {} (DEV_USER)", user.email);
        }
        let mut terminate = signal(SignalKind::terminate())?;
        let mut interrupt = signal(SignalKind::interrupt())?;

        if let Some(port) = measure::port()? {
            let listener = bind((Ipv4Addr::UNSPECIFIED, port).into()).await?;
            #[cfg(feature = "postgres")]
            let pool = self.pool.clone();
            let before = move || {
                #[cfg(feature = "postgres")]
                if let Some(pool) = &pool {
                    let (all, idle) = (f64::from(pool.size()), pool.num_idle() as f64);
                    metrics::gauge!("db_pool_connections", "state" => "idle").set(idle);
                    metrics::gauge!("db_pool_connections", "state" => "used").set((all - idle).max(0.0));
                }
            };
            tokio::spawn(measure::serve(listener, measure::install()?, before));
        }

        let listener = bind(self.address).await?;
        tracing::info!("écoute sur http://{}", listener.local_addr()?);
        let (stop, stopping) = oneshot::channel::<()>();
        let server = axum::serve(listener, self.into_router()).with_graceful_shutdown(async {
            let _ = stopping.await;
        });
        let mut server = tokio::spawn(server.into_future());
        tokio::select! {
            result = &mut server => return Ok(result??),
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
        tracing::info!("arrêt demandé");
        let _ = stop.send(());
        match tokio::time::timeout(DRAIN, server).await {
            Ok(result) => result??,
            Err(_) => tracing::warn!("arrêt sans attendre les dernières requêtes"),
        }
        Ok(())
    }

    /// Le routeur complet, sans rien démarrer : pour les tests de l'app.
    pub fn into_router(self) -> Router {
        #[cfg(feature = "postgres")]
        let pool = self.pool;
        let health = move || async move {
            #[cfg(feature = "postgres")]
            if let Some(pool) = pool {
                let query = sqlx::query("select 1").execute(&pool);
                if !matches!(tokio::time::timeout(Duration::from_secs(2), query).await, Ok(Ok(_))) {
                    return (StatusCode::SERVICE_UNAVAILABLE, "base injoignable");
                }
            }
            (StatusCode::OK, "ok")
        };
        // Ajoutée après la couche : les contrôles de santé ne sont pas comptés.
        self.router.layer(from_fn(measure::track)).route(&self.health, get(health))
    }
}

async fn bind(address: SocketAddr) -> Result<TcpListener> {
    TcpListener::bind(address).await.with_context(|| format!("écoute sur {address}"))
}
