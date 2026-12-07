#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 1 ]]; then
  echo "usage: $0 EMPTY_BACKUP_DIRECTORY" >&2
  exit 2
fi

backup_dir=$(mkdir -p "$1" && cd "$1" && pwd)
if [[ -e "$backup_dir/database.dump" || -e "$backup_dir/garage-data.tar.gz" || -e "$backup_dir/manifest.txt" ]]; then
  echo "Backup directory already contains an artifact; choose an empty directory" >&2
  exit 1
fi

postgres_container=$(docker compose ps -q postgres)
garage_container=$(docker compose ps -q object-storage)
if [[ -z "$postgres_container" || -z "$garage_container" ]]; then
  echo "PostgreSQL and Garage must both be running in this Compose project" >&2
  exit 1
fi

drill_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
table_name="backup_drill_${$}"
object_key="backup-restore-drill/${drill_id}.txt"
object_file=$(mktemp)
restored_file=$(mktemp)
restored_volume="specspace-restore-${$}"
restored_postgres="specspace-restore-postgres-${$}"
restored_garage="specspace-restore-garage-${$}"
garage_port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()')
drill_bucket="${OBJECT_STORAGE_BUCKET:-specspace-dev}"
restore_started=0
source_sentinel_created=0

cleanup() {
  status=$?
  if [[ "$source_sentinel_created" -eq 1 ]]; then
    docker compose exec -T postgres psql -v ON_ERROR_STOP=1 -U specspace -d specspace \
      -c "DROP TABLE IF EXISTS ${table_name}" >/dev/null 2>&1 || true
    SPECSPACE_DRILL_ACCESS="${LOCAL_S3_ACCESS_KEY:-GK00000000000000000000000000000000}" \
    SPECSPACE_DRILL_SECRET="${LOCAL_S3_SECRET_KEY:-local-development-only-secret-key-change-me-000000000000000000000000}" \
      python3 scripts/s3-request.py DELETE "${OBJECT_STORAGE_ENDPOINT:-http://127.0.0.1:3900}" \
      "$drill_bucket" "$object_key" >/dev/null 2>&1 || true
  fi
  if [[ "$restore_started" -eq 1 ]]; then
    docker rm -f "$restored_postgres" "$restored_garage" >/dev/null 2>&1 || true
    docker volume rm "$restored_volume" >/dev/null 2>&1 || true
  fi
  rm -f "$object_file" "$restored_file"
  exit "$status"
}
trap cleanup EXIT

printf 'synthetic backup restore sentinel: %s\n' "$drill_id" > "$object_file"
docker compose exec -T postgres psql -v ON_ERROR_STOP=1 -U specspace -d specspace \
  -c "CREATE TABLE ${table_name} (value text NOT NULL)" \
  -c "ALTER TABLE ${table_name} OWNER TO specspace" \
  -c "INSERT INTO ${table_name} VALUES ('${drill_id}')" >/dev/null
source_sentinel_created=1
SPECSPACE_DRILL_ACCESS="${LOCAL_S3_ACCESS_KEY:-GK00000000000000000000000000000000}" \
SPECSPACE_DRILL_SECRET="${LOCAL_S3_SECRET_KEY:-local-development-only-secret-key-change-me-000000000000000000000000}" \
  python3 scripts/s3-request.py PUT "${OBJECT_STORAGE_ENDPOINT:-http://127.0.0.1:3900}" \
  "$drill_bucket" "$object_key" "$object_file"

scripts/local-backup.sh "$backup_dir"
shasum -a 256 -c <(awk -F= '/database_dump_sha256/ {print $2 "  '"$backup_dir"'/database.dump"}' "$backup_dir/manifest.txt")
shasum -a 256 -c <(awk -F= '/garage_archive_sha256/ {print $2 "  '"$backup_dir"'/garage-data.tar.gz"}' "$backup_dir/manifest.txt")

docker volume create "$restored_volume" >/dev/null
docker run --rm -v "$restored_volume:/restore" -v "$backup_dir:/backup:ro" alpine:3.21 \
  sh -ec 'tar -xzf /backup/garage-data.tar.gz -C /restore'
docker run -d --name "$restored_postgres" -e POSTGRES_PASSWORD=restore-drill \
  -v "$backup_dir:/backup:ro" postgres:17-alpine >/dev/null
restore_started=1
for _ in $(seq 1 60); do
  if docker exec "$restored_postgres" pg_isready -U postgres >/dev/null 2>&1; then break; fi
  sleep 1
done
docker exec "$restored_postgres" pg_isready -U postgres >/dev/null
docker exec "$restored_postgres" psql -U postgres -v ON_ERROR_STOP=1 \
  -c "CREATE ROLE specspace LOGIN PASSWORD 'restore-drill'" >/dev/null
docker exec "$restored_postgres" createdb -U postgres -O specspace specspace
docker exec -i "$restored_postgres" pg_restore -U postgres -d specspace \
  < "$backup_dir/database.dump"
restored_value=$(docker exec "$restored_postgres" psql -U specspace -d specspace -Atc \
  "SELECT value FROM ${table_name}")
[[ "$restored_value" == "$drill_id" ]]

docker run -d --name "$restored_garage" -p "127.0.0.1:${garage_port}:3900" \
  -v "$restored_volume:/var/lib/garage" -v "$PWD/garage.toml:/etc/garage.toml:ro" \
  -e GARAGE_DEFAULT_ACCESS_KEY="${LOCAL_S3_ACCESS_KEY:-GK00000000000000000000000000000000}" \
  -e GARAGE_DEFAULT_SECRET_KEY="${LOCAL_S3_SECRET_KEY:-local-development-only-secret-key-change-me-000000000000000000000000}" \
  -e GARAGE_DEFAULT_BUCKET="$drill_bucket" dxflrs/garage:v2.6.0 \
  /garage server --single-node --default-bucket >/dev/null
restored_object=0
for _ in $(seq 1 60); do
  if SPECSPACE_DRILL_ACCESS="${LOCAL_S3_ACCESS_KEY:-GK00000000000000000000000000000000}" \
    SPECSPACE_DRILL_SECRET="${LOCAL_S3_SECRET_KEY:-local-development-only-secret-key-change-me-000000000000000000000000}" \
    python3 scripts/s3-request.py GET "http://127.0.0.1:${garage_port}" \
      "$drill_bucket" "$object_key" "$restored_file" 2>/dev/null; then
    restored_object=1
    break
  fi
  sleep 1
done
[[ "$restored_object" -eq 1 ]] || { echo "Restored Garage did not serve the sentinel object" >&2; exit 1; }
cmp "$object_file" "$restored_file"

echo "Restore drill passed: PostgreSQL sentinel and Garage object recovered from $backup_dir"
