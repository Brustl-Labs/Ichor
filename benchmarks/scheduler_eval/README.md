# Ichor Scheduler Evaluation Suite (`w1-w8` Core + `w9-w16` Robustness)

Reproducible concurrency and scheduler benchmark suite for Ichor's stackless `async/await` state machines, `M:N` work-stealing executor (`std/tasks`), and cache-line-aligned synchronization primitives (`std/sync`), modeled after `anomalyco/blood`'s `bench/scheduler-eval`.

## Workloads

### Core Workloads (`w1-w8`)
- **`w1`**: Task spawn & join throughput (4,000 lightweight tasks)
- **`w2`**: Parallel fork-join binary tree (depth 8, verifying worker-assisted join without deadlock)
- **`w3`**: Unbalanced work-stealing (single producer worker spawning 256 compute tasks stolen across all workers)
- **`w4`**: Bounded channel ping-pong latency (2,000 round-trips)
- **`w5`**: Long-running blocking server tasks (`spawn_blocking`) + 500 concurrent short tasks on 2 workers (verifies zero fixed-pool starvation)
- **`w6`**: MPMC bounded channel pipeline throughput (4 producers × 2,000 msgs → 4 consumers)
- **`w7`**: Multi-core `CachePadded` + `Atomic` contention (8 tasks × 10,000 ops)
- **`w8`**: Reusable `Barrier` + `Latch` phased synchronization (4 workers × 25 phases)

### Robustness Scenarios (`w9-w16`)
- **`w9`**: Structured `Scope` error propagation & sibling cancellation cascade
- **`w10`**: `Race` dual-source query with immediate loser cancellation & clean wind-down
- **`w11`**: `Timeout` deadline enforcement on stalled tasks
- **`w12`**: Cooperative yield budget fairness (`coop_should_yield` / `task_yield_now`)
- **`w13`**: 10,000 stackless pollable async tasks (zero per-task OS stack allocation)
- **`w14`**: `Semaphore`-throttled concurrency pool (max 3 concurrent across 24 tasks)
- **`w15`**: Unbounded channel burst (4,000 msgs) & close/drain
- **`w16`**: Mixed compiler-lowered `async/await` state machines + `Scope` + `Channel`

## Running

```bash
python3 benchmarks/scheduler_eval/run_scheduler_eval.py --runs 3
```
