# Handover: bb8 `max_lifetime` tuning (Aurora/RDS failover recovery) — move to a Linux machine for accurate measurement

## Why this experiment exists

This is a separate investigation from the bb8-vs-deadpool one in `HANDOVER.md` in this same directory, but reuses the same harness. Context, for whoever picks this up:

- hyperswitch's Postgres pool (`diesel` + `async-bb8-diesel` + `bb8`) defaults `max_lifetime` to bb8's own default of 30 minutes (1800s) — connections are force-closed and replaced after sitting in the pool for that long, regardless of use.
- A real production incident was diagnosed where Aurora demotes the writer to a read replica during/after a failover. The existing TCP-keepalive fix (separately shipped, see hyperswitch PR #13521) only handles *silent connection death* (no RST/FIN, socket just goes dark) — it does **not** help this case, because a demoted connection stays fully alive at the TCP/TLS level. The only symptom is Postgres rejecting writes with `cannot execute INSERT in a read-only transaction` (Postgres error code `25006`). The connection itself looks perfectly healthy to bb8's own `is_valid()` check (a bare `SELECT 1`), so it never gets evicted on its own.
- `max_lifetime` is a blunt but effective backstop for this: it forces bb8 to eventually discard *every* connection, including a healthily-alive-but-wrong-node one, and reconnect through the cluster/writer DNS endpoint, which by then points at the new writer. Empirically (raw Rust repro, not this harness): `max_lifetime=1800` never recovered within a 90s test window after simulating the read-only demotion; `max_lifetime=30` recovered in ~35s.
- Open question this experiment is answering: **what does lowering `max_lifetime` cost you under normal, non-failover, sustained load?** If a short `max_lifetime` meaningfully hurts p95/p99 latency or throughput, that's a real tradeoff to weigh against the faster failover recovery.

## Why this is moving machines

This round ran on a Mac, under **OrbStack** (confirmed via `docker run --rm alpine uname -a` → `Linux ... 6.12.10-orbstack ... aarch64`), not literally on the host's Darwin kernel. But the same caveat from `HANDOVER.md` applies and then some:

- It's still a single laptop: Postgres, the bb8/diesel backend, and Locust are all colocated, sharing the same virtualized CPU scheduler and an internal Docker network — there is no real network hop, so none of these numbers reflect actual RTT to an Aurora cluster, real packet loss, or a genuine multi-host network path.
- `cpuset` pinning (`pg: "0-1"`, `db-bench: "3"` in `docker-compose.yml`) pins to *virtual* CPUs inside the OrbStack VM; the host scheduler still decides which physical/logical cores those land on, same unreliability `HANDOVER.md` already flags for Docker Desktop.
- This particular experiment's signal is **tail latency and variance** (max response time, standard deviation) from connection-recycling stalls — exactly the kind of thing CPU scheduling jitter on a shared, virtualized laptop can pollute. Treat every number below as directional/exploratory only, not a number to put in a capacity-planning doc.

## What's been done

**Code changes** (all currently uncommitted on this branch, `diesel-async-deadpool-benchmark` — need to be committed and pushed):

- `Cargo.toml`: uncommented `default = ["diesel", "actix"]` (was `# default = ...`) so `docker compose up -d --build db-bench` builds with the diesel/bb8 backend without needing extra `--features` build args.
- `src/pooling.rs`, `DieselAsync::build_pool` (the bb8 backend): added a `DB_MAX_LIFETIME_SECS` env var (defaults to `1800`, bb8's own default, if unset), wired into `.max_lifetime(Some(Duration::from_secs(...)))` on the pool builder. This is the only functional change — everything else is plumbing to control it from `.env`/`docker-compose.yml`.
  ```rust
  let max_lifetime_secs: u64 = std::env::var("DB_MAX_LIFETIME_SECS")
      .ok()
      .and_then(|v| v.parse().ok())
      .unwrap_or(1800);
  let pool = Self::ConnectionPool::builder()
      .max_size(max_size)
      .queue_strategy(bb8::QueueStrategy::Fifo)
      .max_lifetime(Some(std::time::Duration::from_secs(max_lifetime_secs)));
  ```
- `docker-compose.yml`, `db-bench` service: `DB_POOL_SIZE` changed from a hardcoded `64` to `${DB_POOL_SIZE:-64}` (so it can be overridden per-run), and added `DB_MAX_LIFETIME_SECS=${DB_MAX_LIFETIME_SECS:-1800}`.

**A real blocker hit and fixed, worth knowing about**: the JTL-reporter backend (`be` service) silently rejects a test run for any scenario name that isn't already a row in its `jtl.scenario` table — and when that happens, `jtl_listener_service.py`'s `_start_test_run()` throws, which locust's `_test_start()` handler catches and turns into `sys.exit(1)`, **killing the entire `locust-master` process** (worker then dies too, since it loses its master). The log signature is:
```
INFO/root: Starting async item in Reporter
ERROR/root: Starting async item in Reporter failed
ERROR/root: Error while starting the test
INFO/locust.web: sys.exit(1) called (use log level DEBUG for callstack)
```
Root cause confirmed from `be`'s own logs: `error: null value in column "scenario_id" of relation "items" violates not-null constraint`. Fix is the same pattern as `HANDOVER.md`'s scenario-seeding step — **any new `SCENARIO_NAME` you invent must be inserted into `jtl.scenario` first**, or the swarm will start (users spawn, requests fire) but the master process will crash within seconds of `test_start`. This is not specific to Linux — it'll bite you there too if you use a new scenario name that isn't seeded.

**Experiment run so far** (this Mac/OrbStack setup, pool_size=20 fixed, exploratory only — see caveat above): 2×2 matrix of `max_lifetime` ∈ {1800, 120} × `user_count` ∈ {20, 10}, each a ~60-78s closed-loop run (`wait_time = between(0,0)`) against `GET /parallel/`.

| | 20 users, lt=1800 | 20 users, lt=120 | 10 users, lt=1800 | 10 users, lt=120 |
|---|---|---|---|---|
| samples | 16,184 | 13,934 | 7,820 | 7,482 |
| throughput (req/s) | 182.96 | 157.42 | 90.59 | 85.54 |
| avg latency | 109ms | 126ms | 110ms | 117ms |
| median latency | 106ms | 109ms | 106ms | 106ms |
| max latency | 536ms | 1738ms | 814ms | 2525ms |
| std deviation | 14.23 | 77.97 | 22.53 | 83.22 |
| error rate | 0% | 0% | 0% | 0% |

Directional read (again, needs Linux confirmation): median latency barely moves with `max_lifetime`, but the tail (max response time, std deviation) roughly triples under `max_lifetime=120` in both concurrency settings — consistent with bb8 replacing a connection in-line on checkout when it's past its lifetime (fresh TCP+TLS+auth round-trip lands directly in whichever request happened to draw that connection). Having idle headroom (10 users vs pool_size=20, vs 20 users with none) softened the throughput hit (5.6% vs 14%) but did **not** shrink the tail effect — worth confirming whether that holds on real hardware or is a virtualization artifact.

## Steps to execute on the new (Linux) machine

### 1. Clone, checkout, check prerequisites
```bash
git clone -b diesel-async-deadpool-benchmark <your-fork-url> parallel
cd parallel
nproc
docker --version && docker compose version
```
(This handover's code changes need to be committed to this branch first — see "Push results back" at the bottom of `HANDOVER.md`, same branch. If you're reading this after that commit landed, they'll already be here.)

### 2. Re-tune `cpuset` for this machine's real core count
Same as `HANDOVER.md` step 2 — `docker-compose.yml` currently has `pg: cpuset: "0-1"`, `db-bench: cpuset: "3"`, tuned for a small laptop VM. Re-pin based on real `nproc` output, keeping `pg` on 2 cores and `db-bench` on 1 unless you want to test a different split.

### 3. Create `.env` (gitignored, not in the repo)
```bash
cat > .env <<'EOF'
DB_MODE=diesel
SERVER_MODE=actix
DATABASE_URL=postgres://postgres:postgres@pg/diesel_demo
SCENARIO_NAME=diesel_bb8_maxlifetime_1800
DB_MAX_LIFETIME_SECS=1800
DB_POOL_SIZE=20
EOF
```
Swap `SCENARIO_NAME` and `DB_MAX_LIFETIME_SECS` together per run (keep them in sync so the JTL report is labeled correctly). `DB_POOL_SIZE=20` was chosen so the 20-concurrent-user runs saturate the pool with zero idle slack, and the 10-user runs have exactly 10 spare connections — deliberate, keep it fixed at 20 across the whole matrix unless you're specifically varying pool size too.

### 4. Bring up the stack
Same as `HANDOVER.md` step 5:
```bash
docker compose up -d pg
docker compose run --rm migration_runner
docker compose up -d --build db-bench
docker compose up -d prometheus cadvisor redis master-nodeexporter grafana jaeger
docker compose up -d db migration be listener fe scheduler   # JTL-reporter stack
docker compose up -d --force-recreate locust-master locust-worker
```

### 5. Apply the JTL-reporter bootstrap (one-time, after first bring-up)
Identical to `HANDOVER.md` step 6 (users/api_tokens/projects/user_project_access) — copy that block verbatim. Then seed **these** scenario names (different from the bb8-vs-deadpool matrix's names):
```bash
docker compose exec -T db psql -U postgres -d jtl_report -c "
INSERT INTO jtl.scenario (name, project_id)
SELECT s.name, p.id FROM jtl.projects p, (VALUES
  ('diesel_bb8_maxlifetime_1800'),('diesel_bb8_maxlifetime_120'),
  ('diesel_bb8_maxlifetime_1800_10u'),('diesel_bb8_maxlifetime_120_10u')
) AS s(name)
WHERE p.project_name='parallel'
ON CONFLICT DO NOTHING;"
```
If you add more `max_lifetime` values or user counts (see "Suggested extensions" below), seed those scenario names the same way **before** starting a swarm with that `SCENARIO_NAME`, or you'll hit the "Starting async item in Reporter failed" crash described above.

### 6. Run the experiment matrix
For each of the 4 combinations (`DB_MAX_LIFETIME_SECS` ∈ {1800, 120} × user_count ∈ {20, 10}), pool_size fixed at 20:

```bash
# 1. Set .env: DB_MAX_LIFETIME_SECS=<1800|120>, SCENARIO_NAME=diesel_bb8_maxlifetime_<1800|120>[_10u]
# 2. Recreate db-bench to pick up the new max_lifetime, and locust to pick up the new scenario name:
docker compose up -d --force-recreate db-bench locust-master locust-worker
# 3. Wait for db-bench healthy, worker connected:
docker compose ps db-bench locust-master locust-worker
docker logs parallel-locust-master-1 --tail 5   # look for "1 workers connected"
# 4. Start the swarm:
curl -s http://localhost:8089/swarm -d "user_count=<20|10>&spawn_rate=10"
# 5. Let it run ~60s, then check for zero failures / crash before trusting the numbers:
curl -s http://localhost:8089/stats/requests | python3 -m json.tool
docker compose ps db-bench locust-master locust-worker   # all must still be Up
# 6. Stop (this triggers the JTL upload — wait for "Number of results not uploaded 0" in the log):
curl -s http://localhost:8089/stop
docker logs parallel-locust-master-1 --tail 5
```

### 7. Known issue: expect intermittent segfaults on `db-bench`
Same as `HANDOVER.md` step 8 — `db-bench` can crash (`Exited (139)`) on either backend, at any point, especially as concurrent requests start overlapping. Just restart and retry:
```bash
docker compose up -d db-bench
# wait for healthy, then re-swarm (reset stats first if a run was mid-flight)
curl -s http://localhost:8089/stats/reset
```

### 8. Pull the JTL report for each run
Grab the `itemId` from the master log right after `/swarm` (logged as `Reporter responded with {'itemId': '...'}`), then:
```bash
# same value as JTL_API_TOKEN in docker-compose.yml's locust-master/locust-worker services
API_TOKEN="<JTL_API_TOKEN from docker-compose.yml>"

# Summary JSON (throughput, latency percentiles, error rate):
curl -s "http://localhost:5002/api/projects/parallel/scenarios/<SCENARIO_NAME>/items/<itemId>" \
  -H "x-access-token: $API_TOKEN" | python3 -m json.tool

# Per-request stats export (xlsx):
curl -s "http://localhost:5002/api/projects/parallel/scenarios/<SCENARIO_NAME>/items/<itemId>/request-stats-export" \
  -H "x-access-token: $API_TOKEN" -o "<label>_request_stats.xlsx"
```
Or view it in the JTL-reporter UI directly: `http://localhost:2020/project/parallel/scenario/<SCENARIO_NAME>/item/<itemId>` (login with the same `admin`/`admin` from the bootstrap, or the API token above if prompted).

### 9. Suggested extensions, if time allows
- Add `max_lifetime=30` to the matrix — this is the value that was actually validated (in a separate raw Rust repro, not this harness) to recover from the read-only-demotion failure mode in ~35s. Seeing what it costs under sustained load at pool_size=20 would directly inform whether 30s is a viable production value or purely a failover-recovery-only setting you'd want to apply temporarily.
- Consider adding a mid-run pool-exhaustion / connection-replacement counter to `db-bench`'s own output (bb8 exposes this via `pool.state().statistics` — `connections_created`, `connections_closed_max_lifetime` — but `db-bench` doesn't currently log or expose it). Right now the tail-latency effect is inferred from response times alone; direct visibility into *when* bb8 actually recycles a connection during the run would confirm the causal story instead of just correlating with it.
- Re-run the pprof-disable check from `HANDOVER.md` step 8 if segfaults are frequent enough to slow this matrix down.

### 10. Write up results
Same structure as `experiment-matrix-report.md`: per-run table (throughput/avg/median/max/stddev/errors, JTL item id, link), then the consolidated comparison table above, updated with real numbers, then a short conclusion on whether the tail-latency cost of a short `max_lifetime` holds up (or changes shape) once CPU scheduling and network are real.

## Push results back to this branch
```bash
git add benchmark-reports/ src/pooling.rs docker-compose.yml Cargo.toml
git commit -m "Add max_lifetime tuning experiment: Linux-machine results"
git push fork diesel-async-deadpool-benchmark   # or origin, per your org's push policy
```
