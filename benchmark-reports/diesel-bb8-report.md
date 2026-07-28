# Benchmark Report: diesel + async-bb8-diesel + bb8

**Feature flag:** `diesel` · **Represents:** hyperswitch's production database stack (`router`, `scheduler`)

## 1. How the server was brought up

```bash
# .env
DB_MODE=diesel
SERVER_MODE=actix
DATABASE_URL=postgres://postgres:postgres@pg/diesel_demo
SCENARIO_NAME=diesel_bb8

# bring up Postgres, run migrations
docker compose up -d pg
docker compose run --rm migration_runner

# build and run the app
docker compose up -d --build db-bench

# bring up monitoring/reporting
docker compose up -d prometheus cadvisor redis master-nodeexporter grafana jaeger
docker compose up -d db migration be listener fe scheduler   # JTL-reporter stack

# bring up load generator, scoped to this backend
docker compose up -d --force-recreate locust-master locust-worker

# reset data before measuring
docker compose exec -T pg psql -U postgres -d diesel_demo -c "TRUNCATE payment_intent RESTART IDENTITY;"
```

This compiles `cargo build --release --features "diesel,actix"`, which selects `pooling::DieselAsync` in `src/pooling.rs` (`async_bb8_diesel::ConnectionManager<PgConnection>` + `bb8::Pool`) and the actix branch of `src/main.rs`.

## 2. Configuration

| | Value |
|---|---|
| Pool | `bb8::Pool` via `async-bb8-diesel` (upstream crates.io `0.2.1` — **not** the `jarnura` git fork, see §5) |
| `diesel` | 2.2.x |
| `diesel-async` | not used on this path |
| `DB_POOL_SIZE` | 64 (`bb8::Pool::builder().max_size(64).queue_strategy(Fifo)`) |
| `pg` container | Postgres 14.5, `cpuset: "0-1"` (2 pinned cores), no memory limit |
| `db-bench` container | `cpuset: "3"` (1 pinned core) + `deploy.resources.limits.cpus: '1'` |
| `synchronous_commit` | `off` (session-wide, via `ALTER SYSTEM` — see comparison report §synchronous_commit for why) |
| `CARGO_BIN_NAME` | `diesel` (sets the Jaeger service name for this build) |

## 3. Load sent

Locust (`locust_home.py`), single `UserBehavior` task looping `GET /parallel/` with `wait_time = between(0, 0)` (no think time — closed workload, concurrency pinned at whatever `user_count` is passed).

```bash
curl -X POST http://localhost:8089/swarm -d "user_count=10&spawn_rate=2"
```
- 10 concurrent users, ramped at 2 users/sec (5s ramp)
- Ran for ~81s wall clock at steady state before `/stop`
- Endpoint under test: `GET /parallel/` — 5 parallel inserts (`tokio::spawn`) into `payment_intent`, a 100ms sleep, then 5 parallel reads by the returned `payment_id`

## 4. Results

Computed by Locust's own `/stats/requests` API (client-side, wall-clock per request) and cross-checked against JTL-reporter's independently-computed `item_stat.overview` for the same run (item id below).

| Metric | Value |
|---|---|
| Total requests | 6,305 |
| Failures | 0 (0%) |
| Throughput | **90.97 req/s** (Locust) / 91.96 req/s (JTL) |
| Avg response time | 106ms |
| Median (p50) | 101.5ms |
| p95 | 110ms |
| p99 | 120ms |
| `db-bench` CPU | 15.47% (of 1 pinned core) |
| `pg` CPU | 20.70% (of 2 pinned cores) |

Both client-measured (Locust) and server-side-computed (JTL-reporter) numbers agree closely, confirming the measurement itself is consistent regardless of which side computed it.

## 5. Issue found and fixed during setup

The repo originally pinned `async-bb8-diesel` to a personal git fork (`jarnura/async-bb8-diesel`), not the upstream crate hyperswitch actually depends on. After bumping `diesel` 2.1→2.2 for version parity with hyperswitch's real pin, this fork **segfaulted (SIGSEGV, exit 139)** the moment a second concurrent request overlapped with an in-flight one — `cargo check` cannot catch this class of bug since it never links/executes the binary. Fixed by switching to the real upstream `async-bb8-diesel = "0.2.1"` (crates.io), matching hyperswitch's actual `Cargo.lock` pin exactly. No crash since.

## 6. Links to visualize this run

- **Grafana — Locust dashboard**: http://localhost:3000/d/VvJxUgCWkw/locust-for-prometheus-2?from=1785154353031&to=1785154434406
- **Grafana — Docker/system dashboard**: http://localhost:3000/d/e3044ee4-f155-4a54-95fc-a8cd3beb9964/docker-and-system-monitoring?from=1785154353031&to=1785154434406
  (Both dashboards also carry a Grafana annotation tagged `diesel-bb8` marking this exact window, visible alongside the deadpool run's annotation for direct side-by-side comparison.)
- **Jaeger — service `diesel`**: http://localhost:16686/search?service=diesel&start=1785154353031000&end=1785154434406000
  Sample trace IDs from this run: `2a174a4410518984325d920dce05f813`, `0c5895983eef8ce5a57234665e954336`, `2e56b8263b03ebb65445e9549d5e7910`
  (Direct link to one: http://localhost:16686/trace/2a174a4410518984325d920dce05f813)
- **JTL-reporter** (`http://localhost:2020`, login `admin`/`admin`): project `parallel`, scenario `diesel_bb8`, item id `ac027e7d-ee93-49ed-a930-dfbbc079a4bd`
