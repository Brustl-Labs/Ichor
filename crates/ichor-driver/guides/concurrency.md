# Concurrency and Structured Tasks

Ichor provides data-race-free concurrency built on `Send`/`Sync` auto-traits and lifetime-free structured concurrency.

## Send and Sync Auto-Traits

- `Send`: safe to transfer ownership across threads.
- `Sync`: safe to share immutable references (`&T`) across threads.
- Primitives and `Box<T>` (where `T: Send`) are automatically `Send`/`Sync`.
- Raw pointers (`*const T`, `*mut T`) are `!Send` and `!Sync` by default.
- Negative impls (`impl !Send for Handle {}`) opt types out; `unsafe impl Send for Handle {}` opts in with a safety invariant.

## Async Functions and Await

```ichor
async fn compute(x: i64) -> i64 {
    return x * 2;
}
```

- Use `async fn` and `.await` for cooperative asynchronous tasks.

## Structured Concurrency (`scope`)

- `scope { ... }` guarantees all spawned child tasks complete before the scope exits, preventing leaked tasks and dangling stack borrows.
- Standard library concurrency primitives live under `std::sync` (`atomic`, `mutex`, `rwlock`, `channel`, `barrier`, `latch`, `semaphore`) and `std::tasks` (`scope`, `executor`, `future`, `cancel`, `race`).
