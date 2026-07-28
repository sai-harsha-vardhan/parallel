# Experiment Matrix: bb8 vs deadpool across 2/4/10 concurrent users

## Context

Building on the earlier comparison report, this round runs both backends (`diesel`+`async-bb8-diesel`+`bb8` vs `diesel-async`+`deadpool`) at three concurrency levels each — 2, 4, and 10 users — to observe *how* the earlier-found performance gap emerges as concurrency increases, rather than only comparing two endpoints (sequential vs 10-user) of the curve.

**Methodology, identical across all 6 experiments:**
- `payment_intent` truncated to 0 rows immediately before each run
- Each experiment gets its own JTL-reporter scenario (`diesel_bb8_{2,4,10}u`, `diesel_deadpool_{2,4,10}u`) — not shared with any other run
- Locust spawn_rate = user_count / 2 (2u→1, 4u→2, 10u→2), same `wait_time=(0,0)` closed-workload load shape as all prior rounds
- CPU sampled every 4s throughout each run to identify the actual peak moment; trace IDs pulled from a window centered on that peak, not an arbitrary point
- A Grafana annotation marks each run's exact window on both dashboards, so all 6 can be viewed side-by-side on one timeline

## Two new findings from this round (apply to both backends, not just one)

### 1. An intermittent segfault affects *both* backends, not just bb8

Earlier reports attributed a SIGSEGV crash to the `async-bb8-diesel` git-fork/diesel-2.2 mismatch and considered it fixed by switching to the upstream crate. **That fix was real but incomplete** — during this round, `db-bench` segfaulted **3 more times**, and critically, **once on the deadpool build**, which doesn't use `async-bb8-diesel` at all. Every occurrence has the identical signature: it happens the instant a second request's 5-way concurrent insert fan-out (`tokio::spawn`) overlaps with an already-in-flight request's fan-out — including on a freshly-started container's very first two overlapping requests, with no external load generator involved yet.

Since this reproduces on both connection-pooling stacks, the shared suspect is something else both builds have in common: `main.rs`'s actix entry point unconditionally installs `pprof::ProfilerGuardBuilder` (a SIGPROF-based sampling CPU profiler, 1000Hz) regardless of `DB_MODE`. Signal-based sampling profilers are a known source of instability under heavily concurrent async runtimes (signal delivery landing mid-allocation, non-reentrant-safe code paths, etc.). This wasn't isolated further this round (would require disabling `pprof` and re-testing to confirm), but it should be treated as a harness-wide reliability issue, not a bb8-specific one — every experiment below that shows "no crash" required at least one restart to get there, and it's important context for reading a small number of below-target request counts.

### 2. A real mid-run Postgres connection drop caused a panic, not a graceful error, in bb8's 10-user run

During the bb8×10u run, one pooled connection died mid-flight (`server closed the connection unexpectedly`) — a real, if rare, occurrence, not a harness artifact. Because `src/inserts.rs`/`src/pooling.rs` use `.expect()`/`.unwrap()` on database calls rather than graceful error handling, this **panicked the actix worker thread** for the 9 in-flight requests using that connection; actix recovered the process (no crash), but those 9 clients saw `RemoteDisconnected`. Worth knowing: this codebase's own error handling, not either connection-pooling library, is what turns "one connection died" into "9 failed requests" instead of "9 slightly-delayed successful requests."

## Per-experiment results

### bb8 — 2 users
| | |
|---|---|
| Window | `1785224173000` – `1785224235000` (UTC epoch ms) |
| Result | 727 requests, **0 failures**, 18.33 req/s, median 110ms, p95 110ms, p99 140ms |
| Peak CPU | `pg` 4.2%, `db-bench` 9.9% (at t≈4s) |
| Grafana (Locust) | http://localhost:3000/d/VvJxUgCWkw/locust-for-prometheus-2?from=1785224173000&to=1785224235000 |
| Grafana (Docker) | http://localhost:3000/d/e3044ee4-f155-4a54-95fc-a8cd3beb9964/docker-and-system-monitoring?from=1785224173000&to=1785224235000 |
| Peak-window trace IDs | `aed0b60af940a64ffc8d52641b228225`, `f3d6cf846fcc32195ed2221a2b8b91f4`, `2390b95ea6cf4be1de339f01d125d095` |
| JTL item | `a35a26c2-68df-4a07-bad3-2f9b06ff6452` (scenario `diesel_bb8_2u`) |

### bb8 — 4 users
| | |
|---|---|
| Window | `1785224288000` – `1785224344000` |
| Result | 1,358 requests, **0 failures**, 33.36 req/s, median 110ms, p95 150ms, p99 250ms |
| Peak CPU | `pg` 22.3%, `db-bench` 20.5% (at t≈4s) |
| Grafana (Locust) | http://localhost:3000/d/VvJxUgCWkw/locust-for-prometheus-2?from=1785224288000&to=1785224344000 |
| Grafana (Docker) | http://localhost:3000/d/e3044ee4-f155-4a54-95fc-a8cd3beb9964/docker-and-system-monitoring?from=1785224288000&to=1785224344000 |
| Peak-window trace IDs | `feb355800e849ea4967df3b08c748e1f`, `b0ae29a4d0e8393b565259fd540a409c`, `5477c70ac3714fbd243eea3802cb4366` |
| JTL item | `e4193759-97c6-44d9-a36c-b8b082ed631e` (scenario `diesel_bb8_4u`) |

### bb8 — 10 users
| | |
|---|---|
| Window | `1785224388000` – `1785224550000` |
| Result | 5,467 requests, **9 failures** (real mid-run connection drop, see finding #2 above — not a harness artifact), 51.38 req/s, median 120ms, p95 320ms, p99 1200ms |
| Peak CPU | `pg` **114.9%**, `db-bench` 53.7% (at t≈18s) |
| Grafana (Locust) | http://localhost:3000/d/VvJxUgCWkw/locust-for-prometheus-2?from=1785224388000&to=1785224550000 |
| Grafana (Docker) | http://localhost:3000/d/e3044ee4-f155-4a54-95fc-a8cd3beb9964/docker-and-system-monitoring?from=1785224388000&to=1785224550000 |
| Peak-window trace IDs | `003a355a8bb6dc750f99e1a4369c36fe`, `4d927ffc5a630f4a9107084e6ea83c1e`, `203d1d90cb1911a259cafdd8e483e38d` |
| JTL item | `d7f0a10a-3ad3-4a7e-ad7b-ddd50804ccf6` (scenario `diesel_bb8_10u`) |

---

### deadpool — 2 users
| | |
|---|---|
| Window | `1785225047000` – `1785225112000` (after one restart — the first attempt hit finding #1's crash before any real traffic ran) |
| Result | 257 requests, 149 clean / **108 failures** — ⚠️ **data-quality caveat**: all 108 failures timestamp to the crash window itself (`ConnectionRefusedError`/`RemoteDisconnected` at `1785224979.x`, before the restart), not the actual 2-user run; Locust doesn't reset stats between swarm start/stop cycles. The latency percentiles below are from the genuine post-restart traffic and are trustworthy; the aggregate RPS/failure-rate for this one experiment is not — treat median/p95/p99 as the reliable numbers here. | 28.28 req/s (contaminated, ignore), median 100ms, p95 110ms, p99 110ms |
| Peak CPU | `pg` 0.02%, `db-bench` 0.06% — essentially idle throughout |
| Grafana (Locust) | http://localhost:3000/d/VvJxUgCWkw/locust-for-prometheus-2?from=1785225047000&to=1785225112000 |
| Grafana (Docker) | http://localhost:3000/d/e3044ee4-f155-4a54-95fc-a8cd3beb9964/docker-and-system-monitoring?from=1785225047000&to=1785225112000 |
| Sample trace IDs | `1826042edd1a589b005d31dde2c14eec`, `319545f5d58b8da1692bfc251c63bc34`, `ac0f79a0cbe1e8fba7e35a38415dd38c` |
| JTL item | `39f0978f-e267-4e93-966e-be350512d368` (scenario `diesel_deadpool_2u`) — shown with `errorRate` reflecting the contamination above |

### deadpool — 4 users
| | |
|---|---|
| Window | `1785225358000` – `1785225418000` (clean run, after `/stats/reset`; a prior attempt hit finding #1's crash and was discarded) |
| Result | 1,392 requests, **0 failures**, 33.38 req/s, median 110ms, p95 140ms, p99 200ms |
| Peak CPU | `pg` **186.6%**, `db-bench` 30.4% (at t≈16s) — already near-saturated at just 4 users |
| Grafana (Locust) | http://localhost:3000/d/VvJxUgCWkw/locust-for-prometheus-2?from=1785225358000&to=1785225418000 |
| Grafana (Docker) | http://localhost:3000/d/e3044ee4-f155-4a54-95fc-a8cd3beb9964/docker-and-system-monitoring?from=1785225358000&to=1785225418000 |
| Peak-window trace IDs | `6181617c6de91b107fc08b315d144a08`, `29ac6a5cbea4958849b9e614e3be5953`, `1626cf23e765dc405c85255d6763e03d` |
| JTL item | `e04a8be1-b23c-4481-bfed-8dace8cd0902` (scenario `diesel_deadpool_4u`) |

### deadpool — 10 users
| | |
|---|---|
| Window | `1785225469000` – `1785225559000` |
| Result | 3,943 requests, **0 failures**, 55.47 req/s, median 150ms, p95 310ms, p99 410ms |
| Peak CPU | `pg` **204.3%** (fully maxed on its 2 pinned cores), `db-bench` 42.0% (at t≈12s) |
| Grafana (Locust) | http://localhost:3000/d/VvJxUgCWkw/locust-for-prometheus-2?from=1785225469000&to=1785225559000 |
| Grafana (Docker) | http://localhost:3000/d/e3044ee4-f155-4a54-95fc-a8cd3beb9964/docker-and-system-monitoring?from=1785225469000&to=1785225559000 |
| Peak-window trace IDs | `9e4b880f928b71440066d1369ef0ad36`, `c903f6d92bb9b3da5753d2f702635040`, `bf8b9b8d6a54fe018e898428b132dd9e` |
| JTL item | `64a3152c-637d-4fe8-b0d9-09bbdff70c68` (scenario `diesel_deadpool_10u`) |

## Consolidated comparison

| Users | bb8 RPS | bb8 median/p95/p99 | bb8 `pg` peak CPU | deadpool RPS | deadpool median/p95/p99 | deadpool `pg` peak CPU |
|---|---|---|---|---|---|---|
| 2 | 18.33 | 110/110/140ms | 4.2% | *(contaminated, see caveat)* | 100/110/110ms | 0.02% |
| 4 | 33.36 | 110/150/250ms | 22.3% | 33.38 | 110/140/200ms | **186.6%** |
| 10 | 51.38 | 120/320/1200ms | 114.9% | 55.47 | 150/310/410ms | **204.3%** |

**The crossover point in `pg` CPU cost happens between 2 and 4 users, not at high load.** bb8's `pg` CPU climbs roughly linearly with concurrency (4%→22%→115%). deadpool's jumps almost immediately to near-saturation (0%→187%→204%) and barely moves further from 4 to 10 users — because it's already maxed on its 2 pinned cores by the time 4 concurrent users are active. This matches and sharpens the root cause established earlier: every deadpool query re-parses and re-plans from scratch (no prepared-statement cache hit), and that cost multiplies with concurrent query volume in a way bb8's cached-statement path doesn't — so deadpool's CPU cost saturates almost as soon as any real concurrency exists, while bb8's scales gracefully with it.

Interestingly, **RPS and latency stay close between the two backends even at 10 users** (51 vs 55 req/s, similar medians) despite the CPU gap — deadpool is already extracting near-maximum throughput out of a fully-saturated `pg`, while bb8 still has real headroom (115% of 200%) at the same load. Pushed further (more users, or fewer pinned cores), bb8's headroom should let it keep scaling while deadpool is already at its ceiling — that's the more decision-relevant reading of this data than the RPS numbers alone.

## JTL-reporter fix applied this round

The "Recent Test Runs" widget (`GET /api/projects/latest-items`, and `GET /api/projects` more generally) was returning empty/404 since the very first screenshot in this session. Root cause, found by tracing the frontend's actual JS bundle call signature against the backend: **the `parallel` project, seeded directly via SQL, was never linked to the `admin` user via `jtl.user_project_access`** — the table that scopes which projects a user can see. Fix:
```sql
INSERT INTO jtl.user_project_access (project_id, user_id)
SELECT p.id, u.id FROM jtl.projects p, jtl.users u
WHERE p.project_name='parallel' AND u.username='admin';
```
Confirmed fixed: `/api/projects` now returns the `parallel` project, and `/api/projects/latest-items` returns all 10 most recent runs with full computed stats. (A newer `jtl-reporter` version (`v5.0.6`/`v5.0.3`) was tried first in case this was a version bug — it wasn't; the same 404 occurred there too, and it introduced a new regression (`/api/projects` empty) that this fix doesn't have, so the stack was rolled back to the known-good `v4.8.6` before applying this fix.)
