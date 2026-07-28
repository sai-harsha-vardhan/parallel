# Comparison Report: diesel+bb8 (hyperswitch) vs diesel-async+deadpool (vault)

## Context

hyperswitch (`router`) pools Postgres via `diesel` + `async-bb8-diesel` + `bb8`. `hyperswitch-card-vault` (locker) pools via `diesel-async` + `deadpool` natively. A prior investigation (`~/MyWork/global/hyperswitch-db-pool-analysis/`) established that the two stacks diverge sharply in **pool-recovery behavior**: `async-bb8-diesel` serializes every connection health-check behind one shared mutex, so a single silently-dead connection (the Aurora/RDS failover case) freezes bb8's *entire* pool; deadpool has no such lock and degrades gracefully. This report is the empirical follow-up — local, side-by-side load tests of both stacks on identical hardware, using the harness in this repo.

**This round measured steady-state throughput/latency, not failover/recovery** (that remains the highest-value follow-up, per the earlier scoping decision). What it found was not what was expected going in.

## Methodology

Both runs used:
- The exact same `pg` container (Postgres 14.5), same `cpuset: "0-1"` (2 pinned cores), same `synchronous_commit=off` setting
- The exact same `db-bench` resource limits (`cpuset: "3"`, `cpus: '1'`)
- `payment_intent` truncated to 0 rows immediately before each run
- Identical Locust load: 10 users, spawn_rate=2, `GET /parallel/` (5 parallel inserts → 100ms sleep → 5 parallel reads), no concurrent diagnostic queries during the measurement window
- ~80s wall clock per run at steady state

Full per-run detail, exact commands, and dashboard/trace links: [`diesel-bb8-report.md`](./diesel-bb8-report.md), [`diesel-async-deadpool-report.md`](./diesel-async-deadpool-report.md).

## Results

| Metric | diesel + bb8 | diesel-async + deadpool | Delta |
|---|---|---|---|
| Failures | 0% | 0% | — |
| Throughput | 90.97 req/s | 55.02 req/s | **-40%** |
| Median latency | 101.5ms | 140ms | +38ms |
| p95 | 110ms | 300ms | **+173%** |
| p99 | 120ms | 350ms | **+192%** |
| `db-bench` CPU | 15.5% | 33.2% | +17.7pp |
| `pg` CPU | 20.7% | **203.0%** (maxed on 2 cores) | +182pp |

Both are stable — zero errors on either side. But `pg` is the bottleneck in the deadpool run, fully saturating its 2 pinned cores, while the identical workload against the bb8 build leaves `pg` mostly idle.

## Root cause: diesel-async is not hitting its own prepared-statement cache

This was tracked down empirically, not guessed, using Postgres's own statement log (`log_statement = 'all'`) captured cleanly (no other traffic in the window) for 3 identical sequential requests against each backend.

**bb8 (diesel/async-bb8-diesel)** — 5 physical connections handled all 3 requests (30 query executions), and the read query's plan was cached and reused:
```
6 [9682] execute __diesel_stmt_0   (connection-validation ping, reused 6×)
3 [9682] execute __diesel_stmt_1   (the read-by-id SELECT, reused 3× — same cached name every time)
3 [9682] execute <unnamed>          (the INSERT — libpq's normal unnamed-statement path)
```
(same pattern repeated identically across all 5 connections: 9678–9682)

**deadpool (diesel-async/tokio-postgres)** — every single execution, even the *identical* read query on a *demonstrably reused* connection, got a brand-new, never-repeated statement name:
```
1 [9320] execute s47
1 [9320] execute s1424     <- same connection PID reused, but a totally new statement name
1 [9321] execute s50
1 [9321] execute s46       <- same story
```
Every `(PID, statement name)` pair in the clean trace occurred exactly once — no reuse at all, for any query shape, on any connection.

**What this means**: under bb8, Postgres parses and plans the read query *once* per connection and reuses that plan forever after. Under deadpool, Postgres does a full parse+plan on *every single query execution*, forever. That's real, avoidable CPU cost, and it directly explains the ~10x CPU gap on `pg` and the resulting throughput/latency difference. This is a client-driver/query-execution behavior (`tokio-postgres` via `diesel-async`), not something the pool manager (bb8 vs deadpool) itself controls — deadpool and bb8 both just hand out whatever connection object their respective diesel integration constructs.

## Why this matters for the migration decision — and why it doesn't change it (yet)

**This is very likely a fixable configuration/usage gap, not an inherent property of deadpool or diesel-async.** `diesel-async`'s `AsyncPgConnection` does have an internal `StatementCache` keyed by query type/SQL text — it's just not engaging in this setup. Before treating this throughput gap as a real strike against migrating:

1. **Confirm whether vault's actual production code has the same gap.** vault's `create_database_connection_pool` uses the same plain `AsyncDieselConnectionManager::new(database_url)` constructor with no special cache configuration — if vault's diesel-async version behaves the same way ours does, **vault's production locker may already be paying this same per-query parse/plan tax today**, which would itself be a significant, independent finding worth surfacing regardless of hyperswitch's migration decision.
2. **Check for a diesel-async version or config difference.** This harness pinned `diesel-async = "0.5.0"`, matching vault's own pin — so version skew is unlikely to be the explanation, but a cache-size or cache-config knob may exist that isn't being set.
3. **The original migration driver is untouched by this finding.** The RCA's core argument — that `async-bb8-diesel`'s shared mutex causes bb8's *entire pool* to freeze on a single silently-dead connection (the actual Aurora/RDS failover scenario), while deadpool degrades gracefully — is about failure recovery, not steady-state throughput. Nothing in this round's results changes that. A slower-but-self-healing pool during a failover event is still very plausibly the better production trade-off than a faster pool that freezes solid for minutes.

**Recommendation**: investigate the statement-cache gap (both as a fix candidate for this harness and as a possible real finding about vault's production behavior) before running the decisive comparison. Once resolved, re-run this exact benchmark — if the gap closes, deadpool's throughput/latency profile is likely competitive or better, and the RCA's recovery-behavior advantage stands as the primary reason to migrate. If it doesn't close, that's itself important input to the migration cost/benefit call.

## Other findings from this round (context, not blockers)

- **A version-bump-induced segfault was found and fixed.** The `async-bb8-diesel` dependency was pinned to a personal git fork (not hyperswitch's real upstream pin); bumping `diesel` 2.1→2.2 for version parity caused it to segfault under concurrent load. Fixed by switching to the real upstream crate (`async-bb8-diesel = "0.2.1"`) — now matches hyperswitch's actual `Cargo.lock` exactly, and the crash is gone. `cargo check` could not have caught this; it only surfaced under real concurrent load.
- **`synchronous_commit=off`** was applied to this local Postgres instance to remove a Mac-Docker-Desktop-specific fsync latency tax (~12ms → ~0.5ms per insert on this VM) from the measurements. This affects both runs equally and doesn't change the comparison, but means absolute latency numbers here are lower than a default-durability Postgres would show.
- **This is a Mac (Docker Desktop, Apple Silicon) local environment**, not Linux. `cpuset` pins virtual CPUs inside the Docker VM rather than real host cores, and platform-emulation overhead was observed for some auxiliary images. The relative comparison (both runs, same machine, same day) should be directionally meaningful; absolute numbers should not be read as production-representative.

## Monitoring/visualization changes made for this round

- Grafana annotations added to both dashboards marking each run's exact time window (tags `diesel-bb8` / `diesel-async-deadpool`), so both are visible side-by-side on the same panels.
- `CARGO_BIN_NAME=${DB_MODE}` added to `db-bench`'s environment, so Jaeger shows each backend as a separate service (`diesel` vs `async_diesel`) instead of both reporting as `demo`.
- `locust_home.py`'s `scenario_name` parameterized via `SCENARIO_NAME` env var, so JTL-reporter stores the two runs as distinct, comparable scenarios (`diesel_bb8` / `diesel_async_deadpool`) instead of both landing in one bucket.

## Next steps

1. Investigate the diesel-async statement-cache gap — check `StatementCache`/`StatementCacheKey` behavior directly, and whether vault's production locker shows the same pattern.
2. Re-run this exact benchmark after any fix, to see if the throughput/latency gap closes.
3. Build the fault-injection/recovery scenario (silent connection death mid-load) that the original RCA identified as the real differentiator — this round deliberately didn't include it.
4. Consider widening the benchmark schema to match current hyperswitch's actual `payment_intent`/`payment_attempt` column counts for more representative row-size/TOAST behavior (deferred from the original scoping, still not done).
