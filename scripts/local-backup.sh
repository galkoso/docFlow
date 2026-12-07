#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 1 ]]; then
  echo "usage: $0 BACKUP_DIRECTORY" >&2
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

garage_volume=$(docker inspect --format '{{range .Mounts}}{{if eq .Destination "/var/lib/garage"}}{{.Name}}{{end}}{{end}}' "$garage_container")
if [[ -z "$garage_volume" ]]; then
  echo "Could not identify the Garage data volume" >&2
  exit 1
fi

docker compose exec -T postgres pg_dump -U specspace -d specspace --format=custom > "$backup_dir/database.dump"

garage_stopped=0
restart_garage() {
  if [[ "$garage_stopped" -eq 1 ]]; then
    docker compose start object-storage >/dev/null
  fi
}
trap restart_garage EXIT

# Garage stores metadata in SQLite. Stop it while archiving so the volume copy
# includes a consistent database and its object blocks.
docker compose stop object-storage >/dev/null
garage_stopped=1
docker run --rm \
  -v "$garage_volume:/source:ro" \
  -v "$backup_dir:/backup" \
  alpine:3.21 \
  tar -czf /backup/garage-data.tar.gz -C /source .
docker compose start object-storage >/dev/null
garage_stopped=0
docker compose up -d --wait object-storage >/dev/null

{
  printf 'format=specspace-local-backup-v1\n'
  printf 'created_utc=%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  printf 'compose_project=%s\n' "$(docker inspect --format '{{index .Config.Labels "com.docker.compose.project"}}' "$postgres_container")"
  printf 'postgres_image=%s\n' "$(docker inspect --format '{{.Config.Image}}' "$postgres_container")"
  printf 'garage_image=%s\n' "$(docker inspect --format '{{.Config.Image}}' "$garage_container")"
  printf 'garage_volume=%s\n' "$garage_volume"
  printf 'database_dump_sha256=%s\n' "$(shasum -a 256 "$backup_dir/database.dump" | cut -d ' ' -f 1)"
  printf 'garage_archive_sha256=%s\n' "$(shasum -a 256 "$backup_dir/garage-data.tar.gz" | cut -d ' ' -f 1)"
} > "$backup_dir/manifest.txt"

echo "Local backup created at $backup_dir"
