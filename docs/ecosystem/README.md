# Ichor Built-in Ecosystem (`std/ui`, `std/db`, `std/net`, `std/encoding`)

Ichor provides a batteries-included, Blood-style built-in ecosystem written in `.ichor` on top of Ichor's ownership/borrow-checked memory model and zero-copy `std::bytes` primitives, backed by an isolated C11 C ABI runtime bridge (`crates/ichor-codegen/src/ecosystem_runtime_c.rs`).

## Architecture & Module Layout

All ecosystem modules live in dedicated namespaces under `std/`:

| Module | File(s) | Description |
| :--- | :--- | :--- |
| **Encoding** | `std/encoding/json.ichor` | `BytesMut`-backed JSON serializer, zero-copy top-level field reader, and ASCII/number buffer helpers. |
| **Encoding** | `std/encoding/protobuf.ichor` | Protobuf wire-format encoder & zero-copy cursor decoder (`varint`, zigzag `sint64`, `fixed32`, `fixed64`, length-delimited `bytes`). |
| **TCP** | `std/net/tcp.ichor` | Safe POSIX IPv4 loopback `TcpListener` and `TcpStream` abstractions (`eco_tcp_*`). |
| **GPU UI** | `std/ui/gpu.ichor`, `std/ui/widgets.ichor` | GPU device, window/surface lifecycle, recorded binary `GpuCommandBuffer`, `gpu_queue_submit`, input events (`UiEvent`), `UiVStack`/`UiHStack` layouts, dark theme, and widgets (`Panel`, `Label`, `Button`, `ProgressBar`, `Badge`). |
| **SQL / SQLite** | `std/db/sql.ichor`, `std/db/sqlite.ichor` | Generic SQL value/type/transaction abstractions and embedded SQLite3 bindings (`:memory:` and file-backed, DDL/DML, parameterized prepared statements, typed column getters, and RAII-style scoped transactions with auto-rollback). |
| **HTTP/1.1** | `std/net/http.ichor` | HTTP/1.1 method & status constants, zero-copy request/response parser, case-insensitive header lookup, exact/prefix path routing, JSON response helpers, and real TCP loopback transport. |
| **gRPC** | `std/net/grpc.ichor` | gRPC status codes (`0..16`), RFC 7540 9-byte HTTP/2 binary frame codec, Length-Prefixed-Message (LPM) framing, protobuf metadata/headers/trailers, and unary + server-streaming TCP RPC helpers. |

## C ABI Runtime Bridge (`eco_*`)

Low-level native interop is isolated to `crates/ichor-typeck/src/eco_builtins.rs` and `crates/ichor-codegen/src/ecosystem_runtime_c.rs`, and is only emitted into generated C11 when a program imports and calls ecosystem intrinsics:

- **Headless GPU Rasterizer (`eco_gpu_*`)**: Provides a deterministic RGBA8 software framebuffer & 2D rasterizer (rounded rects, alpha blending, lines, crisp 5x7 bitmap font, pixel readback, PPM export) so GPU UI tests and visual demos run cleanly in headless CI without physical display hardware, while leaving clean dispatch hooks for native Vulkan/Metal/DX12 backends.
- **Dynamic SQLite3 Loader (`eco_sqlite_*`)**: Loads `libsqlite3.so.0` / `libsqlite3.so` / `libsqlite3.dylib` via `dlopen`/`dlsym` at runtime — avoiding hard `-lsqlite3` link-time requirements in minimal CI environments while executing the real SQLite3 engine.
- **POSIX Loopback TCP (`eco_tcp_*`)**: Real kernel loopback sockets (`127.0.0.1:0` ephemeral port binding, `TCP_NODELAY`, configurable timeouts) for deterministic, zero-external-network HTTP/1.1 and gRPC end-to-end tests.

## Runnable Examples

All runnable examples live under `examples/ecosystem/`:

```bash
# 1. Headless GPU UI dashboard (exports /tmp/ichor_gpu_ui_demo.ppm)
./target/release/ichor run examples/ecosystem/gpu_ui_demo.ichor

# 2. Embedded SQLite3 :memory: DB with transactions & aggregation (prints 150)
./target/release/ichor run examples/ecosystem/sqlite_demo.ichor

# 3. End-to-end loopback HTTP/1.1 JSON server & client (prints 200)
./target/release/ichor run examples/ecosystem/http_server_client_demo.ichor

# 4. End-to-end loopback gRPC unary RPC with Protobuf (prints 42)
./target/release/ichor run examples/ecosystem/grpc_demo.ichor
```

## Running the Ecosystem Test Suite

All unit, integration, and end-to-end tests run automatically via Cargo and in CI:

```bash
cargo test -p ichor-driver --test ecosystem_tests
```

Individual `.ichor` test files can also be executed directly:

```bash
./target/release/ichor run std/encoding/encoding_test.ichor
./target/release/ichor run std/db/sqlite_test.ichor
./target/release/ichor run std/ui/gpu_test.ichor
./target/release/ichor run std/net/http_test.ichor
./target/release/ichor run std/net/grpc_test.ichor
```
