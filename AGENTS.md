# AGENTS.md

sasurahime: macOS developer cache cleaner (Rust). `CLAUDE.md` is a symlink to this file.

```bash
make ci              # canonical gate (fmt + clippy + tests + e2e)
make test-nextest    # per-test timing + retries 2
```

Target platform: macOS (arm64 + x86_64) only.
