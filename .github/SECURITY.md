# Security Policy & Compiler Soundness Register

## Reporting a Vulnerability or Soundness Bug

Security vulnerabilities—including **compiler memory-safety soundness bugs** (any safe `.ichor` program that compiles without error yet exhibits use-after-free, double-free, dangling reference dereference, or undefined behavior from mutable aliasing)—are treated as high-priority security issues.

- **Do not** open a public issue with exploit details for unpatched remote code execution or sandbox escapes.
- Report privately to the Brustl Labs security maintainers via GitHub Security Advisories for `Brustl-Labs/Ichor`.
- Include:
  1. Minimal `.ichor` reproducer (must use `.ichor` extension).
  2. Compiler command and backend (`--backend=native`, `--backend=cranelift`, `--backend=llvm`, `--backend=c`).
  3. Expected compile-time diagnostic (`E03XX`) vs. observed behavior.

---

## Memory Safety & Soundness Boundary (Pre-Alpha v0.1)

Ichor enforces compile-time memory safety in `crates/ichor-borrowck` using a **lifetime-free ownership model** with `view T` / `mut view T`, deterministic signature-local origin inference, and lexical/arena scope-escape checks. See [`docs/ownership-spec.md`](../docs/ownership-spec.md) for the normative specification.

### Enforced Guarantees in Safe `.ichor`
- Single ownership with deterministic RAII drops for `Box<T>` and owning structs (no silent GC or runtime reference counting).
- Compile-time rejection of use-after-move, double-move, conditional move, and loop-carried move errors (`E0301`).
- Compile-time rejection of mutation of immutable bindings and mutation through `view T` (`E0302`, `E0303`, `E0304`).
- Compile-time rejection of simultaneous mutable aliasing (`mut view T` overlapping with any other `view T` or `mut view T`, including across view moves, reborrows, and call arguments) (`E0305`, `E0306`).
- Compile-time rejection of mutation or move while borrowed (`E0307`, `E0308`).
- Compile-time rejection of dangling returns, lexical scope escapes, and arena scope escapes (`E0309`, `E0310`, `E0311`).
- Compile-time rejection of moving non-`Copy` values out of borrowed views (`E0313`) and raw pointer dereferencing in safe code (`E0215`).

---

## Ownership Soundness Register

Every documented ownership rule is tracked below with its enforcement status, diagnostic code(s), and CI-verified `.ichor` conformance fixtures under `tests/conformance/ownership/`.

| Rule ID | Invariant | Error Code(s) | Status | Compile-Pass Test | Compile-Fail Test(s) |
| --- | --- | --- | --- | --- | --- |
| `OWN-01` | Single ownership & deterministic RAII drop | — | **Enforced** | `pass/own01_raii_ownership.ichor` | `fail/own02_use_after_move.ichor` |
| `OWN-02` | Move semantics / no use-after-move or double-free | `E0301` | **Enforced** | `pass/own02_move_and_reinit.ichor` | `fail/own02_use_after_move.ichor`, `fail/own02_double_move_struct.ichor` |
| `OWN-03` | Definite initialization across branches & early returns | `E0301` | **Enforced** | `pass/own03_branch_diverging_move.ichor` | `fail/own03_conditional_move.ichor` |
| `OWN-04` | Loop-carried move & re-initialization safety | `E0301` | **Enforced** | `pass/own04_loop_reinit_move.ichor` | `fail/own04_loop_use_after_move.ichor` |
| `OWN-05` | Immutability by default (`let` vs `let mut`) | `E0302`, `E0303` | **Enforced** | `pass/own05_mutability.ichor` | `fail/own05_mutate_immutable.ichor`, `fail/own05_mut_view_immutable.ichor` |
| `OWN-06` | Lifetime-free immutable `view T` | `E0304` | **Enforced** | `pass/own06_shared_views.ichor` | `fail/own06_mutate_through_view.ichor` |
| `OWN-07` | Lifetime-free exclusive `mut view T` | `E0303`, `E0305` | **Enforced** | `pass/own07_mut_view_exclusive.ichor` | `fail/own07_double_mut_view.ichor` |
| `OWN-08` | Aliasing XOR mutability (shared vs mut, call args) | `E0305`, `E0306` | **Enforced** | `pass/own08_disjoint_borrows.ichor` | `fail/own08_mut_and_shared_alias.ichor`, `fail/own08_aliasing_call_args.ichor` |
| `OWN-09` | Owner mutation & move freeze while borrowed | `E0307`, `E0308` | **Enforced** | `pass/own09_mutate_after_nll_release.ichor` | `fail/own09_mutate_while_viewed.ichor`, `fail/own09_move_while_viewed.ichor` |
| `OWN-10` | Non-lexical release & borrow transfer on view move/copy | `E0305`, `E0306`, `E0307` | **Enforced** | `pass/own10_nll_and_view_transfer.ichor` | `fail/own10_alias_after_mut_view_move.ichor`, `fail/own10_mutate_after_view_copy.ichor` |
| `OWN-11` | Transitive reborrow lock & origin propagation | `E0306`, `E0307`, `E0309` | **Enforced** | `pass/own11_reborrow_safe.ichor` | `fail/own11_reborrow_escape.ichor`, `fail/own11_use_while_reborrowed.ichor` |
| `OWN-12` | Deterministic signature-local origin inference across calls | `E0309`, `E0311` | **Enforced** | `pass/own12_call_origin_param.ichor` | `fail/own12_call_origin_local_escape.ichor` |
| `OWN-13` | No escaping local views on function return | `E0309` | **Enforced** | `pass/own13_return_param_view.ichor` | `fail/own13_return_local_view.ichor`, `fail/own13_return_branch_local_view.ichor` |
| `OWN-14` | Lexical scope-escape prevention | `E0310` | **Enforced** | `pass/own14_outer_scope_view.ichor` | `fail/own14_inner_scope_escape.ichor` |
| `OWN-15` | Arena-escape & arena-reset safety | `E0311`, `E0305`, `E0308` | **Enforced** | `pass/own15_arena_scoped_view.ichor` | `fail/own15_arena_return_escape.ichor`, `fail/own15_arena_scope_escape.ichor`, `fail/own15_arena_reset_while_viewed.ichor` |
| `OWN-16` | No move out of borrowed view & safe raw-pointer boundary | `E0313`, `E0215` | **Enforced** | `pass/own16_copy_from_view.ichor` | `fail/own16_move_out_of_view.ichor`, `fail/own16_raw_ptr_deref.ichor` |

---

## Known Pre-Alpha Soundness Gaps & Unverified Boundaries

In keeping with transparent compiler security discipline, the following edge cases and upcoming language features are explicitly tracked as **open pre-alpha gaps** until implemented and proven sound:

| Gap ID | Area | Current Status | Risk / Tracking Notes |
| --- | --- | --- | --- |
| `GAP-01` | **Closure captures** | Language feature not yet implemented in parser/typeck | When closures are added, capture-by-view vs capture-by-move and escaping closure origin checks must be integrated into `ichor-borrowck` before stabilization. |
| `GAP-02` | **Generic type instantiation & parametric polymorphism** | Full generics not yet implemented in parser/typeck | When generic functions/structs are added, `Copy` vs move-only bounds and origin propagation through generic `view T` fields must be verified per monomorphized/parametric signature. |
| `GAP-03` | **Views stored inside struct fields** | Struct fields of `view T` type are not yet escape-tracked across arbitrary field projections | Storing a local `view T` inside a struct and returning that struct is not yet rejected by field-sensitive origin propagation; tracked for next milestone. |
| `GAP-04` | **Partial struct field moves** | Whole-struct move is tracked; moving a single non-`Copy` field out of an owned struct is not yet tracked per-field | Moving `s.box_field` out of an owned struct twice is a known pre-alpha gap (`OWN-02` partial-move extension). Moving out of a *borrowed* view (`v.box_field`) IS already rejected (`E0313`). |
| `GAP-05` | **Standard library low-level `mem_*` / `sys_*` intrinsics** | Currently isolated by convention in `std/alloc/allocator.ichor` and `std/sys/` | Formal `unsafe { ... }` block syntax and enforcement forbidding `mem_*` / `sys_*` outside `unsafe` blocks are planned to replace module-level convention. |
| `GAP-06` | **Concurrency (`Send`/`Sync`) & FFI boundaries** | Out of scope for this spec | Thread-safety marker traits and FFI capability policies are tracked in separate specifications. |
| `GAP-07` | **Disjoint field borrows** | Conservative (sound) over-approximation | Borrowing `&mut s.a` and `&mut s.b` simultaneously is currently rejected conservatively (`E0305`) because borrows track root places; this is a usability limitation, not a soundness hole. |
