# Benchmark Report: diesel-async + deadpool

**Feature flag:** `async_diesel` (repointed from its original bb8-hybrid meaning — see note below) · **Represents:** hyperswitch-card-vault's (locker) production database stack

> Note on naming: this repo originally had two diesel-async-adjacent paths — a `diesel-async + bb8` hybrid (feature `async_diesel`) that didn't correspond to any real production setup and was never fully wired, and a separately-added `diesel_async_deadpool` feature. These were consolidated into one: `async_diesel` now means diesel-async + deadpool (vault-parity), and the redundant bb8-hybrid internals were removed rather than carrying two dead/half-working paths.

## 1. How the server was brought up

```bash
# .env
DB_MODE=async_diesel
SERVER_MODE=actix
DATABASE_URL=postgres://postgres:postgres@pg/diesel_demo
SCENARIO_NAME=diesel_async_deadpool

# (pg, migrations, monitoring/reporting stack — same as the bb8 report, already up)

# build and run the app
docker compose up -d --build db-bench

# bring up load generator, scoped to this backend
docker compose up -d --force-recreate locust-master locust-worker

# reset data before measuring
docker compose exec -T pg psql -U postgres -d diesel_demo -c "TRUNCATE payment_intent RESTART IDENTITY;"
```

This compiles `cargo build --release --features "async_diesel,actix"`, which selects `pooling::DieselPureAsync` in `src/pooling.rs` (`diesel_async::pooled_connection::deadpool::Pool<AsyncPgConnection>`, via `AsyncDieselConnectionManager`) and the actix branch of `src/main.rs`.

## 2. Configuration

| | Value |
|---|---|
| Pool | `diesel_async::pooled_connection::deadpool::Pool` (diesel-async's own built-in deadpool integration — **not** the separate `deadpool-diesel` crate; confirmed this matches vault's actual `src/storage.rs` exactly) |
| `diesel` | 2.2.x |
| `diesel-async` | 0.5.0, features `["postgres", "deadpool"]` |
| `DB_POOL_SIZE` | 64 (`Pool::builder(manager).max_size(64)` — only `max_size` is set, matching vault's shipped config: no `recycle_timeout`/`create_timeout`/`wait_timeout`, deliberately not the RCA's hardened recommendation) |
| `pg` container | Postgres 14.5, `cpuset: "0-1"` (2 pinned cores), no memory limit — identical to the bb8 run |
| `db-bench` container | `cpuset: "3"` (1 pinned core) + `deploy.resources.limits.cpus: '1'` — identical to the bb8 run |
| `synchronous_commit` | `off` (same Postgres instance/setting as the bb8 run) |
| `CARGO_BIN_NAME` | `async_diesel` (sets the Jaeger service name for this build) |

## 3. Load sent

Identical to the bb8 run — same `locust_home.py`, same endpoint, same parameters:
```bash
curl -X POST http://localhost:8089/swarm -d "user_count=10&spawn_rate=2"
```
10 concurrent users, spawn_rate 2/sec, ~85s wall clock at steady state.

## 4. Results

| Metric | Value |
|---|---|
| Total requests | 4,125 |
| Failures | 0 (0%) |
| Throughput | **55.02 req/s** (Locust) / 53.28 req/s (JTL) |
| Avg response time | 168.7ms |
| Median (p50) | 140ms |
| p95 | 300ms |
| p99 | 350ms |
| `db-bench` CPU | 33.24% (of 1 pinned core) |
| `pg` CPU | **202.97%** (maxed on its 2 pinned cores) |

No crashes, no errors — this backend is stable. But under identical load, identical hardware, identical Postgres instance and settings, throughput is ~40% lower and `pg` itself is the bottleneck (fully saturated on both pinned cores, vs 20.7% in the bb8 run). See the comparison report for the root-cause analysis.

## 5. Links to visualize this run

- **Grafana — Locust dashboard**: http://localhost:3000/d/VvJxUgCWkw/locust-for-prometheus-2?from=1785154796153&to=1785154880899
- **Grafana — Docker/system dashboard**: http://localhost:3000/d/e3044ee4-f155-4a54-95fc-a8cd3beb9964/docker-and-system-monitoring?from=1785154796153&to=1785154880899
  (Annotation tagged `diesel-async-deadpool` marks this window; view it alongside the `diesel-bb8` annotation on the same dashboard for a direct side-by-side.)
- **Jaeger — service `async_diesel`**: http://localhost:16686/search?service=async_diesel&start=1785154796153000&end=1785154880899000
  Sample trace IDs from this run: `4290460284c3abf428c3016a08a6b833`, `0ea9019e5df42c56d27b5ab9aee66455`, `f89e11c2238ff841d9f4c35fd24e109f`
  (Direct link to one: http://localhost:16686/trace/4290460284c3abf428c3016a08a6b833)
- **JTL-reporter** (`http://localhost:2020`, login `admin`/`admin`): project `parallel`, scenario `diesel_async_deadpool`, item id `e38b3d2f-f527-4146-adec-5872df48b8b3`
