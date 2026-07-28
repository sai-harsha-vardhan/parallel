# Handover: bb8 vs deadpool benchmark — move to a Linux machine for accurate CPU pinning

## Why this is moving machines

All work so far ran on a Mac via Docker Desktop, where `cpuset` pins containers to *virtual* CPUs inside Docker Desktop's Linux VM — macOS's own scheduler still decides which real physical cores those virtual CPUs land on, with no guaranteed stable mapping. The central open question from this investigation (why does deadpool's Postgres CPU saturate so much faster than bb8's under concurrency?) is fundamentally CPU-bound, so the numbers need to come from a real Linux machine, where `cpuset` pins directly to actual physical/logical cores via the host kernel's cgroup controller — no virtualization layer in between. That's the whole reason for this handover; everything else here is either already-done setup or the next steps to run there.

## What's been done (full detail in the other files in this directory)

- **Goal**: decide whether to migrate hyperswitch's DB layer from `diesel`+`async-bb8-diesel`+`bb8` (current) to `diesel-async`+`deadpool` (matching hyperswitch-card-vault's actual production setup).
- **This repo (`parallel`)** is a purpose-built benchmarking harness: an actix server exposing `GET /parallel/` (5 parallel inserts → 100ms sleep → 5 parallel reads by generated `payment_id`), Locust for load generation, Prometheus+Grafana+cAdvisor+node-exporter for resource monitoring, Jaeger for distributed tracing, JTL-reporter for structured per-run result storage.
- **Code changes made** (all in this branch, `diesel-async-deadpool-benchmark`):
  - Added a working `diesel-async`+`deadpool` backend (feature flag `async_diesel` — repurposed from a previously-unused `diesel-async`+`bb8` hybrid that never worked, rather than adding a third redundant flag).
  - Bumped `diesel` 2.1→2.2 and switched `async-bb8-diesel` from a stale personal git fork to the real upstream crate (`0.2.1`), matching hyperswitch's actual pin.
  - Fixed `locust_home.py`'s target host (was pointed at itself instead of `db-bench`) and parameterized `scenario_name` via `SCENARIO_NAME` env var.
  - Fixed `docker-compose.yml`: port conflicts, a deprecated node-exporter image tag, added `CARGO_BIN_NAME=${DB_MODE}` so Jaeger separates traces by backend.
- **Root cause found** (see `comparison-report.md`): `diesel-async` is not hitting its own prepared-statement cache — every query gets freshly parsed/planned by Postgres, confirmed directly from Postgres's own statement log (`__diesel_stmt_1` reused every time under bb8; a brand-new unique statement name every single time under deadpool, even on the same connection). This is what drives Postgres CPU to ~200% (fully saturating 2 pinned cores) under deadpool at just 4 concurrent users, vs ~20-115% for bb8 at the same loads (see `experiment-matrix-report.md` for the full 2/4/10-user matrix, all Grafana links, and trace IDs).
- **Two reliability issues found, both still open** (not fixed, just documented):
  1. An intermittent segfault, affecting **both** backends, triggered when two requests' internal 5-way concurrent insert fan-outs overlap. Prime suspect: `pprof::ProfilerGuardBuilder` (a SIGPROF-based sampling profiler) is installed unconditionally in `main.rs` regardless of backend — signal-based profilers are a known source of instability under heavily concurrent async runtimes. **Not confirmed** — disabling `pprof` and re-testing would confirm or rule this out, and is a good task for the new machine given it should reproduce more reliably there.
  2. A real mid-run Postgres connection drop caused a panic (via `.expect()`/`.unwrap()` in `src/inserts.rs`/`src/pooling.rs`) instead of a graceful error — an error-handling gap in this codebase's own code, not either connection-pooling library.
- **JTL-reporter's "Recent Test Runs" bug fixed**: root cause was a missing `jtl.user_project_access` row (see exact SQL below) — not a version bug, not a broken route.

## Steps to execute on the new (Linux) machine

### 1. Clone and check prerequisites
```bash
git clone -b diesel-async-deadpool-benchmark https://github.com/sai-harsha-vardhan/parallel.git
cd parallel
nproc                    # note the real core count — needed for step 2
docker --version && docker compose version
```

### 2. Re-tune `cpuset` for this machine's real core count
`docker-compose.yml` currently has (tuned for the old Mac's 10-CPU Docker Desktop VM — **these values are almost certainly wrong here and must be changed**):
```yaml
pg:
  cpuset: "0-1"       # 2 cores
db-bench:
  cpuset: "3"         # 1 core
```
Pick real, non-overlapping physical cores based on `nproc` output — e.g. on an 8-core box, `pg: cpuset: "2-3"`, `db-bench: cpuset: "4"`, leaving cores 0-1 free for the OS/Docker daemon itself and avoiding any cores a NUMA-aware setup reserves. Keep the ratio (`pg` gets 2 cores, `db-bench` gets 1) unless you specifically want to test a different split.

### 3. Revert host ports if no longer needed
`pg` and `redis` are remapped to `5434`/`6380` — that was only to dodge conflicts with unrelated containers on the previous machine. If nothing else on this machine uses `5432`/`6379`, revert them in `docker-compose.yml` (purely cosmetic, doesn't affect the benchmark).

### 4. Create `.env` (gitignored, not in the repo)
```bash
cat > .env <<'EOF'
DB_MODE=diesel
SERVER_MODE=actix
DATABASE_URL=postgres://postgres:postgres@pg/diesel_demo
SCENARIO_NAME=diesel_bb8_2u
EOF
```
`DB_MODE` is `diesel` (bb8) or `async_diesel` (deadpool) — swap per experiment. `SCENARIO_NAME` should be unique per experiment (see naming convention in step 7).

### 5. Bring up the stack
```bash
docker compose up -d pg
docker compose run --rm migration_runner
docker compose up -d --build db-bench
docker compose up -d prometheus cadvisor redis master-nodeexporter grafana jaeger
docker compose up -d db migration be listener fe scheduler   # JTL-reporter stack
docker compose up -d --force-recreate locust-master locust-worker
```

### 6. Apply the JTL-reporter fixes (one-time, after first bring-up)
JTL-reporter ships with no seed data — bootstrap a user, API token, project, and the project-access grant that was the actual root cause of the "Recent Test Runs" bug:
```bash
docker compose exec -T db psql -U postgres -d jtl_report -c "INSERT INTO jtl.users (username, password) VALUES ('admin', '\$2b\$10\$2nhChZQvucx37QwRhcQqz.FqqxDl08rwT.faHkPtEobizm/F0fHtu');"
# (that hash is bcrypt('admin') — login will be admin/admin)
docker compose exec -T db psql -U postgres -d jtl_report -c "
INSERT INTO jtl.api_tokens (token, description, created_by)
SELECT 'at-ed78f00c-a43d-48b8-bf2a-b616e53be118', 'bootstrap', id FROM jtl.users WHERE username='admin';"
docker compose exec -T db psql -U postgres -d jtl_report -c "INSERT INTO jtl.projects (project_name) VALUES ('parallel');"
docker compose exec -T db psql -U postgres -d jtl_report -c "
INSERT INTO jtl.user_project_access (project_id, user_id)
SELECT p.id, u.id FROM jtl.projects p, jtl.users u
WHERE p.project_name='parallel' AND u.username='admin';"
docker compose exec -T db psql -U postgres -d jtl_report -c "
INSERT INTO jtl.scenario (name, project_id)
SELECT s.name, p.id FROM jtl.projects p, (VALUES
  ('diesel_bb8_2u'),('diesel_bb8_4u'),('diesel_bb8_10u'),
  ('diesel_deadpool_2u'),('diesel_deadpool_4u'),('diesel_deadpool_10u')
) AS s(name)
WHERE p.project_name='parallel';"
```
JTL UI: `http://localhost:2020`, login `admin`/`admin`.

### 7. Run the experiment matrix
Repeat this for all 6 combinations (`DB_MODE` ∈ {`diesel`, `async_diesel`} × `user_count` ∈ {2, 4, 10}):

```bash
# 1. Set .env: DB_MODE=<diesel|async_diesel>, SCENARIO_NAME=diesel_<bb8|deadpool>_<N>u
# 2. Rebuild only if DB_MODE changed since the last run:
docker compose up -d --build db-bench
# 3. Always recreate locust to pick up the new SCENARIO_NAME:
docker compose up -d --force-recreate locust-master locust-worker
# 4. Always reset Locust's cumulative stats before a fresh run:
curl -s http://localhost:8089/stats/reset
# 5. Always truncate before measuring:
docker compose exec -T pg psql -U postgres -d diesel_demo -c "TRUNCATE payment_intent RESTART IDENTITY;"
# 6. Start the swarm (spawn_rate = user_count/2, min 1):
date +%s000   # record start epoch ms
curl -s -X POST http://localhost:8089/swarm -d "user_count=<N>&spawn_rate=<N/2 or 1>"
# 7. Monitor every ~4s to find the peak and confirm no crash (see "known issue" below):
docker compose ps db-bench   # must stay "healthy" — if it shows Exited(139), see below
docker stats --no-stream parallel-db-bench-1 parallel-pg-1
# 8. After ~30-60s, capture final stats, stop, record end time:
curl -s http://localhost:8089/stats/requests | python3 -m json.tool
curl -s http://localhost:8089/stop
date +%s000
docker compose logs locust-master --tail 15 | grep -i itemid   # JTL item id for this run
# 9. Pull trace IDs from the peak window (service name = diesel or async_diesel):
curl -s "http://localhost:16686/api/traces?service=<diesel|async_diesel>&start=<peak_epoch_us>&end=<peak_epoch_us+3000000>&limit=10"
# 10. Add a Grafana annotation for this window:
curl -s -u admin:admin -X POST http://localhost:3000/api/annotations \
  -H "Content-Type: application/json" \
  -d '{"time": <start_ms>, "timeEnd": <end_ms>, "tags": ["experiment", "<diesel-bb8|diesel-deadpool>-<N>u"], "text": "<description>"}'
```

### 8. Known issue: expect intermittent segfaults
`db-bench` may segfault (`docker compose ps -a` shows `Exited (139)`) at any point, on either backend, especially right as concurrent requests start overlapping. This is a known, unresolved issue (see above) — just restart and retry:
```bash
docker compose up -d db-bench
# wait for "healthy", then re-run curl /swarm (after /stats/reset if a swarm was mid-run when it crashed)
```
**If you have time**: try commenting out the `pprof::ProfilerGuardBuilder` setup block in `src/main.rs`'s actix `main()` function, rebuild, and see if the crash stops reproducing — that would confirm/deny the current suspicion and is worth fixing properly before treating any Linux-machine numbers as final.

### 9. Write up results
Follow the same structure as `experiment-matrix-report.md` in this directory — per-experiment table (window, RPS/median/p95/p99/failures, peak CPU, Grafana links, trace IDs, JTL item id), then a consolidated comparison table, then update the analysis with whatever's different now that CPU pinning is real (in particular: does bb8's CPU-scaling advantage over deadpool hold up, shrink, or grow once pinning is accurate?).

## Push results back to this branch
```bash
git add benchmark-reports/
git commit -m "Add Linux-pinned benchmark results"
git push origin diesel-async-deadpool-benchmark   # or your own fork, per your org's push policy
```
