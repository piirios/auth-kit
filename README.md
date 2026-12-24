# auth-kit

Ce que mes apps axum ont en commun : utilisateur connecté, base Postgres, secrets, adresse de santé, mesures Prometheus et arrêt propre.

Faite pour un serveur personnel, où Traefik et Rauthy gèrent la connexion devant l'app. Publique pour que Cargo la télécharge sans clé, sans promesse de stabilité.

## Installer

```toml
auth-kit = { git = "https://github.com/piirios/auth-kit", rev = "IDENTIFIANT_DU_COMMIT" }
```

Il faut Rust 1.88, axum 0.8 et, avec la base, sqlx 0.8. Sans base : `default-features = false`.

`rev` fige la version : prendre l'identifiant du dernier [commit](https://github.com/piirios/auth-kit/commits/master), et le changer pour mettre à jour.

> **Attention.** `User` croit les en-têtes `X-Forwarded-User…`. L'app ne doit être joignable qu'à travers un proxy qui les efface chez les visiteurs.

## Démarrer

```rust
use axum::{Json, Router, middleware::from_extractor, routing::get};
use auth_kit::{Server, User, db};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let pool = db::connect().await?;
    sqlx::migrate!().run(&pool).await?;
    let app = Router::new()
        .route("/api/me", get(async |user: User| Json(user)))
        .route_layer(from_extractor::<User>());   // toutes les routes ci-dessus exigent un compte
    Server::new(app).database(&pool).run().await
}
```

`Server` écoute sur `0.0.0.0:8080`, ce que change `.address(…)`. Il ajoute l'adresse de santé, `/api/health` ou celle donnée à `.health(…)` : l'app ne doit pas la déclarer elle-même. Avec `.database(&pool)`, elle répond 503 si la base ne répond pas.

À SIGTERM ou Ctrl-C, il laisse huit secondes aux requêtes en cours, puis s'arrête.

## Utilisateur

`User { id, email, groups }` se demande comme paramètre d'une route. Sans compte, la réponse est 401 et `{ "error": "unauthorized" }`. `Option<User>` ne refuse personne.

- `user.require_group("admin")?` répond 403 aux autres. La route rend alors `Result<_, auth_kit::Denied>`, ou une erreur de l'app qui sait se construire depuis `Denied`.
- Garder `id` en base, pas `email` : une adresse peut changer.
- `route_layer` ne protège que les routes déclarées avant lui.

L'identité vient des en-têtes `X-Forwarded-User…`, que le serveur remplit en mode `proxy` et efface partout ailleurs. En mode `app` ou `public`, personne n'est donc jamais connecté.

**En local**, `DEV_USER=moi@exemple.fr` remplace la connexion, avec `DEV_GROUPS=admin,famille` si besoin. L'app refuse de démarrer si `DEV_USER` est défini là où `/run/secrets` existe, donc dans tout conteneur du serveur.

## Jetons, pour Claude et les autres programmes

Un programme ne passe pas la page de connexion. Il obtient un jeton auprès de Rauthy, au nom d'un compte, et l'envoie à chaque appel. Avec `features = ["tokens"]` :

```rust
let mcp = Router::new().route("/mcp", post(answer)).route_layer(from_extractor::<User>());
let mcp = Tokens::new("https://app.exemple.fr/mcp", "https://auth.exemple.fr/auth/v1/", &[CLAUDE])?.protect(mcp);
let app = app.merge(mcp);
```

`User` marche alors comme ailleurs. Sans jeton valable, la réponse est 401 et dit où se connecter : Claude ouvre la page de connexion tout seul.

- **Adresse protégée** (premier argument) : exactement celle que l'on donne à Claude. Un jeton fait pour une autre app est refusé.
- **Programmes acceptés** (dernier argument) : `CLAUDE` pour claude.ai et ses applications, dont les connecteurs servent aussi dans Claude Code. `CLAUDE_CODE` ne sert qu'à le relier en direct : le jeton arrive alors sur `localhost`, où un autre programme du même ordinateur peut le demander à sa place. Rauthy donne un jeton à tout programme qui se présente. Sans cette liste, un site piégé pourrait en obtenir un en faisant cliquer un compte connecté.
- Le compte connecté par le serveur et `DEV_USER` restent acceptés.
- Si Rauthy ne répond pas et que ses clés ne sont pas encore connues, la réponse est 503.
- Un compte désactivé garde son accès jusqu'à la fin de son jeton, trente minutes au plus par défaut.

Côté serveur, l'adresse doit être ouverte dans `deploy.toml` et déclarée dans Rauthy.

## Base

- `db::connect()` ouvre `DATABASE_URL` avec quatre connexions au plus : deux versions tournent ensemble pendant un déploiement, et le serveur en accorde dix.
- `db::exclusive(&pool, "nom", tâche)` exécute la tâche, sauf si une autre version de l'app le fait déjà. Elle rend alors `None` sans attendre.

## Secrets

`secret("CLE")?` lit `/run/secrets/CLE`, ou la variable `CLE` en local. Elle rend `None` si rien n'est réglé.

## Mesures

Avec `[metrics] enabled = true` dans `deploy.toml`, l'agent donne `METRICS_PORT` à l'app, et `Server` y ouvre `/metrics`. Ce port n'est jamais joignable depuis le web. Sans la variable, rien n'est ouvert.

| Mesure | Étiquettes |
| --- | --- |
| `http_requests_total` | `method`, `route`, `status` |
| `http_request_duration_seconds` | `method`, `route` |
| `db_pool_connections` | `state` : `used` ou `idle` |

`route` est le modèle, comme `/api/tasks/{id}`, et « autre » pour une adresse inconnue. Pour ajouter une mesure : `auth_kit::metrics::counter!("mails_total").increment(1)`. Ne jamais mettre d'utilisateur ni d'identifiant dans une étiquette.

## Essayer

`./essai.sh` lance l'app de `examples/` avec une vraie base. Il faut Docker, curl et Rust.
