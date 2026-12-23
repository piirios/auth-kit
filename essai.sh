#!/usr/bin/env bash
# Essaie la bibliothèque avec une vraie base. Il faut Docker, curl et Rust.
set -euo pipefail
cd "$(dirname "$0")"
base=auth-kit-essai-$$ log=$(mktemp)
app="" other=""
trap 'kill $app $other 2>/dev/null || true; docker rm -f "$base" >/dev/null; rm -f "$log"' EXIT
fail() { echo "ÉCHEC : $*" >&2; cat "$log" >&2; exit 1; }
same() { [[ $1 == "$2" ]] || fail "$3 : reçu « $1 », attendu « $2 »"; }

docker run -d --name "$base" -e POSTGRES_PASSWORD=x -p 127.0.0.1::5432 "${POSTGRES_IMAGE:-postgres:18-alpine}" >/dev/null &
cargo build -q --example essai
wait $!
for _ in $(seq 60); do docker exec "$base" pg_isready -q -h 127.0.0.1 && break; sleep 0.5; done
# Comme sur le serveur : un compte ordinaire, propriétaire de sa base.
docker exec "$base" psql -qU postgres -c "create role essai login password 'x'" -c "create database essai owner essai"
DATABASE_URL=postgres://essai:x@$(docker port "$base" 5432 | head -1)/essai
export DATABASE_URL
essai=${CARGO_TARGET_DIR:-target}/debug/examples/essai

url=http://127.0.0.1:18080
code() { curl -s -m 5 -o /dev/null -w '%{http_code}' "$@"; }
ready() { for _ in $(seq 50); do [[ $(code "$1/api/health") == 200 ]] && return; sleep 0.1; done; fail "l'app ne démarre pas"; }
who=(-H 'X-Forwarded-User: u1' -H 'X-Forwarded-User-Email: chlo%C3%A9@exemple.fr' -H 'X-Forwarded-User-Groups: famille')

PORT=18080 METRICS_PORT=19090 "$essai" 2>> "$log" & app=$!
PORT=18081 "$essai" 2>> "$log" & other=$!
ready "$url"; ready http://127.0.0.1:18081

echo "== Connexion"
same "$(code $url/api/me)" 401 "sans compte"
same "$(code $url/api/tasks/1)" 401 "route sans paramètre User"
same "$(curl -s $url/)" inconnu "route publique"
same "$(curl -s "${who[@]}" $url/api/me)" '{"id":"u1","email":"chloé@exemple.fr","groups":["famille"]}' "compte"
same "$(code "${who[@]}" $url/api/admin)" 403 "mauvais groupe"
same "$(curl -s "${who[@]}" -H 'X-Forwarded-User-Groups;' $url/api/tasks/7)" 7 "route avec compte"

echo "== Tâche réservée à une seule version"
curl -s "${who[@]}" -X POST $url/api/sync > "$log.1" & first=$!
sleep 0.4
same "$(curl -s "${who[@]}" -X POST http://127.0.0.1:18081/api/sync)" "déjà en cours" "deux versions à la fois"
wait $first; same "$(cat "$log.1")" fait "première version"; rm -f "$log.1"
same "$(curl -s "${who[@]}" -X POST http://127.0.0.1:18081/api/sync)" fait "verrou rendu"

echo "== Mesures"
curl -s "${who[@]}" $url/api/tasks/8 $url/n-importe-quoi -X INVENTE >/dev/null
page=$(curl -s http://127.0.0.1:19090/metrics)
for line in 'http_requests_total{method="GET",route="/api/tasks/{id}",status="200"} 1' \
  'http_requests_total{method="GET",route="/api/tasks/{id}",status="401"} 1' \
  'http_requests_total{method="autre",route="autre",status="200"} 1' \
  'http_request_duration_seconds_bucket{method="GET",route="/api/me",le="+Inf"} 2' \
  'db_pool_connections{state="used"} 0'; do
  grep -qF "$line" <<< "$page" || fail "mesure absente : $line dans $page"
done
grep -q 'health\|n-importe\|INVENTE\|chlo' <<< "$page" && fail "mesure de trop"
same "$(curl -s $url/metrics)" page "mesures visibles sur le port de l'app"

echo "== Base coupée"
docker pause "$base" >/dev/null
same "$(code $url/api/health)" 503 "santé sans base"
docker unpause "$base" >/dev/null
ready "$url"

echo "== Arrêt"
start=$(date +%s%N); kill -TERM $other; wait $other || fail "arrêt en erreur"
(( $(date +%s%N) - start < 1000000000 )) || fail "arrêt trop long"
other=""
curl -s "${who[@]}" $url/api/slow > "$log.1" & slow=$!
sleep 0.4; kill -TERM $app
wait $slow; same "$(cat "$log.1")" fini "requête en cours coupée"; rm -f "$log.1"
wait $app || fail "arrêt en erreur"
app=""

echo "== Utilisateur local"
DEV_USER=moi@exemple.fr DEV_GROUPS=admin PORT=18080 "$essai" 2>> "$log" & app=$!
ready "$url"
same "$(curl -s $url/)" moi@exemple.fr "utilisateur local"
same "$(curl -s $url/api/admin)" admin "groupe local"
echo "Tout est bon."
