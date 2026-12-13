#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
guard="$here/check-migrations.sh"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

failures=0
check() {
  local name="$1"; shift
  if "$@"; then echo "ok   — $name"; else echo "FAIL — $name"; failures=$((failures + 1)); fi
}
passes() { "$guard" "$dir" >/dev/null 2>&1; }
fails() { ! "$guard" "$dir" >/dev/null 2>&1; }
says() {
  local out
  out="$("$guard" "$dir" 2>&1 || true)"
  grep -qF "$1" <<<"$out"
}

n=0
dir=""
core=""
fresh() {
  n=$((n + 1))
  dir="$tmp/$n"
  core="$dir/crates/cctui-package"
  local ws="$dir/crates/cctui-server"
  mkdir -p "$dir/migrations" "$core/schema" "$core/src" "$ws/schema" "$ws/src" "$dir/crates/cctui-guard/schema" \
    "$dir/crates/cctui-server-kernel/src"
  echo 'pub const LEGACY_BASELINE: i64 = 191;' >"$dir/crates/cctui-server-kernel/src/schema.rs"
  touch "$dir/migrations/001_create_sessions.sql" \
    "$dir/migrations/191_file_blobs.up.sql" "$dir/migrations/191_file_blobs.down.sql" \
    "$core/schema/0001_execution.sql" "$core/schema/0002_machine_launches.sql" \
    "$ws/schema/0001_workspace.sql" "$dir/crates/cctui-guard/schema/workflow.v1.json"
  core_entries
  cat >"$ws/src/schema.rs" <<'EOF'
pub const BOOTSTRAP: &str = include_str!("../schema/0001_workspace.sql");
pub async fn provision() {
    install_package(conn, "workspace", &[Migration { version: 1, sql: BOOTSTRAP }], adopted).await
}
EOF
}
core_entries() {
  {
    cat <<'EOF'
pub const BOOTSTRAP: &str = include_str!("../schema/0001_execution.sql");
pub struct Migration {
    pub version: i64,
    pub sql: &'static str,
}
pub const MIGRATIONS: &[Migration] = &[
    Migration { version: 1, sql: BOOTSTRAP },
    Migration {
        version: 2,
        sql: include_str!("../schema/0002_machine_launches.sql"),
    },
EOF
    printf '%s\n' "$@"
    echo '];'
  } >"$core/src/schema.rs"
}
entry() { printf '    Migration { version: %s, sql: include_str!("../schema/%s") },' "$1" "$2"; }
search_stream() {
  local ws="$dir/crates/cctui-server"
  mkdir -p "$ws/schema/search" "$ws/src/schema"
  touch "$ws/schema/search/0001_transcript_search.sql"
  search_entries "$(search_entry 1 0001_transcript_search.sql)" "$@"
}
search_entries() {
  {
    echo 'pub const SEARCH: &[Migration] = &['
    printf '%s\n' "$@"
    echo '];'
  } >"$dir/crates/cctui-server/src/schema/search.rs"
}
search_entry() {
  printf '    Migration { version: %s, sql: include_str!("../../schema/search/%s") },' "$1" "$2"
}

check "the real tree passes" "$guard"

fresh
check "a well-formed tree passes" passes

fresh
touch "$dir/migrations/192_new_table.up.sql" "$dir/migrations/192_new_table.down.sql"
check "a legacy migration past the baseline fails" fails
check "the legacy failure names the file" says "migrations/192_new_table.up.sql"

fresh
touch "$dir/migrations/20261101120000_new_table.up.sql"
check "a timestamped legacy migration fails" fails

fresh
touch "$dir/migrations/notes.txt"
check "a stray file in the legacy dir fails" fails

fresh
touch "$core/schema/0003_execution_stops.sql" "$core/schema/0003_session_viewers.sql"
core_entries "$(entry 3 0003_execution_stops.sql)" "$(entry 3 0003_session_viewers.sql)"
check "two branches adding the same package version fails" fails
check "the duplicate names both files" says "version 3 is used by both 0003_execution_stops.sql and 0003_session_viewers.sql"

fresh
touch "$core/schema/0003_execution_stops.sql" "$core/schema/0003_session_viewers.sql"
core_entries "$(entry 3 0003_execution_stops.sql)" "$(entry 4 0003_session_viewers.sql)"
check "a duplicate file number fails even when registered as distinct versions" fails

fresh
touch "$core/schema/0003_execution_stops.sql"
check "an unregistered package migration fails" fails
check "the unregistered file is named" says "0003_execution_stops.sql: not registered"

fresh
touch "$dir/crates/cctui-server/schema/0002_tiles.sql"
check "an unregistered workspace migration fails" fails

fresh
touch "$core/schema/0003_execution_stops.sql"
core_entries "$(entry 3 0003_execution_stops.sql)" "$(entry 4 0003_execution_stops.sql)"
check "a migration registered twice fails" fails

fresh
touch "$core/schema/0004_session_name.sql"
core_entries "$(entry 4 0004_session_name.sql)"
check "a gap in a package's versions fails" fails
check "the gap names the missing version" says "version 3 is missing"

fresh
touch "$core/schema/0003_execution_stops.sql"
core_entries "$(entry 4 0003_execution_stops.sql)"
check "a version that does not match its file fails" fails

fresh
touch "$core/schema/0003-execution-stops.sql"
core_entries "$(entry 3 0003-execution-stops.sql)"
check "a malformed package file name fails" fails

fresh
mkdir -p "$dir/crates/cctui-new/schema"
touch "$dir/crates/cctui-new/schema/0001_new.sql"
check "a package stream without src/schema.rs fails" fails

fresh
touch "$core/schema/0003_execution_stops.sql"
core_entries "$(entry 3 0003_execution_stops.sql)"
check "the next package version passes" passes

compat() { echo "pub const COMPAT: &[(i64, Compat)] = &[$1];" >>"$core/src/schema.rs"; }

fresh
echo 'DROP TABLE public.sessions;' >"$core/schema/0003_drop_sessions.sql"
core_entries "$(entry 3 0003_drop_sessions.sql)"
check "an unmarked DROP fails" fails
check "the unmarked DROP names the file, line and verdict" \
  says "0003_drop_sessions.sql: drops, renames or tightens (line 1: DROP TABLE public.sessions;); declare (3, Compat::Breaking)"

fresh
echo 'DROP TABLE public.sessions;' >"$core/schema/0003_drop_sessions.sql"
core_entries "$(entry 3 0003_drop_sessions.sql)"
compat "(3, Compat::Breaking)"
check "a DROP marked breaking passes" passes

fresh
echo 'DROP INDEX IF EXISTS public.idx_old;' >"$core/schema/0003_drop_index.sql"
core_entries "$(entry 3 0003_drop_index.sql)"
compat "(3, Compat::Additive)"
check "a DROP reviewed as additive passes" passes

fresh
echo 'DROP TABLE public.sessions;' >"$core/schema/0003_drop_sessions.sql"
core_entries "$(entry 3 0003_drop_sessions.sql)"
compat "(2, Compat::Breaking)"
check "a verdict for another version does not cover the DROP" fails

fresh
printf 'ALTER TABLE public.sessions\n    RENAME COLUMN name TO title;\n' >"$core/schema/0003_rename.sql"
core_entries "$(entry 3 0003_rename.sql)"
check "an unmarked RENAME fails" fails
check "the RENAME names its line" says "(line 2: RENAME COLUMN name TO title;)"

fresh
echo 'ALTER TABLE public.sessions ALTER COLUMN name SET NOT NULL;' >"$core/schema/0003_tighten.sql"
core_entries "$(entry 3 0003_tighten.sql)"
check "an unmarked SET NOT NULL fails" fails

fresh
echo 'ALTER TABLE public.sessions ADD COLUMN owner uuid NOT NULL;' >"$core/schema/0003_owner.sql"
core_entries "$(entry 3 0003_owner.sql)"
check "an unmarked NOT NULL column without a default fails" fails

fresh
echo 'ALTER TABLE public.sessions ALTER COLUMN name TYPE varchar(64);' >"$core/schema/0003_retype.sql"
core_entries "$(entry 3 0003_retype.sql)"
check "an unmarked column type change fails" fails

fresh
printf '%s\n' "-- drop nothing: rename nothing" \
  "ALTER TABLE public.sessions ADD COLUMN state text NOT NULL DEFAULT 'drop'" \
  "    CHECK (state IN ('keep', 'drop'));" >"$core/schema/0003_additive.sql"
core_entries "$(entry 3 0003_additive.sql)"
check "an additive migration needs no verdict, whatever its comments and strings say" passes

fresh
compat "(9, Compat::Breaking)"
check "a verdict for a version without a migration fails" fails
check "the stray verdict is named" says "COMPAT declares version 9, which has no migration"

ws="crates/cctui-server"

fresh
search_stream
check "a second stream in its own directory numbers from one and passes" passes

fresh
search_stream
touch "$dir/$ws/schema/search/0002_more.sql"
check "an unregistered file in a second stream fails" fails
check "the unregistered stream file is named with its registry" \
  says "$ws/schema/search/0002_more.sql: not registered in $ws/src/schema/search.rs"

fresh
search_stream
touch "$dir/$ws/schema/search/0002_more.sql"
echo 'const MORE: &str = include_str!("../schema/search/0002_more.sql");' >>"$dir/$ws/src/schema.rs"
check "a stream file registered in another stream's registry fails" fails

fresh
search_stream "$(search_entry 1 0001_other.sql)"
touch "$dir/$ws/schema/search/0001_other.sql"
check "two branches adding the same version to a second stream fails" fails
check "the second stream's duplicate names both files" \
  says "$ws/schema/search: version 1 is used by both 0001_other.sql and 0001_transcript_search.sql"

fresh
search_stream "$(search_entry 3 0003_later.sql)"
touch "$dir/$ws/schema/search/0003_later.sql"
check "a gap in a second stream fails" fails
check "the second stream's gap names the missing version" says "$ws/schema/search: version 2 is missing"

fresh
search_stream
rm "$dir/$ws/src/schema/search.rs"
check "a second stream without its registry fails" fails
check "the missing registry is named" says "no $ws/src/schema/search.rs registers these migrations"

fresh
search_stream
cat >>"$dir/$ws/src/schema.rs" <<'EOF'
fn derived() -> Migration { Migration { version: 1, sql: derived_sql() } }
EOF
check "a version registered without a file fails" fails

fresh
search_stream
echo 'fn derived() -> Migration { Migration { sql: derived_sql(), ..MIGRATIONS[0] } }' \
  >>"$dir/$ws/src/schema.rs"
check "a baseline derived from a registered one passes" passes

fresh
mkdir -p "$dir/$ws/schema/search/deeper"
search_stream
check "a nested stream directory fails" fails

fresh
mkdir -p "$dir/$ws/schema/Search"
touch "$dir/$ws/schema/Search/0001_x.sql"
check "a malformed stream name fails" fails

[ "$failures" -eq 0 ] || { echo "$failures check(s) failed"; exit 1; }
echo "all checks passed"
