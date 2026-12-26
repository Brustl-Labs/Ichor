# Diagnostics and Error Codes

Ichor emits structured diagnostics with error codes, source spans, and machine-readable output formats.

## Error Code Categories

- `E01xx`: Lexer, parser, and module resolution errors (e.g. `E0121` unresolved import, `E0122` circular import)
- `E02xx`: Type checking and name resolution errors (e.g. `E0211` undefined variable)
- `E03xx`: Ownership and borrow checking errors (`E0301` use-after-move, `E0302`–`E0304` mutability, `E0305`–`E0306` aliasing, `E0307`–`E0308` mutated while borrowed, `E0309` dangling reference)
- `E04xx`: Unsafe boundary violations (`E0401` raw ptr deref, `E0402` unsafe fn, `E0403` extern FFI, `E0404` static mut, `E0405` unchecked cast)
- `E05xx`: Package manifest, lockfile, and capability violations (`E0501`–`E0505`)

## Output Formats

```sh
ichor check src/main.ichor --format=tty
ichor check src/main.ichor --format=compact
ichor check src/main.ichor --format=json
ichor check src/main.ichor --format=sarif
```

Use `--format=json` for programmatic tooling and `--max-errors=<N>` to bound diagnostic volume.
