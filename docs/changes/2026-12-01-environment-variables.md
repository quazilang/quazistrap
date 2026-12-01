# Environment variables use the `QZ_` prefix

Date: 2026-12-01

Audience: Quazi users and tool authors ([CLI](../CLI.md)).

Every environment variable read by `qz`, the runtime and the scripts was
renamed from `QUAZI_*` to `QZ_*`, and roots became paths:

| Before | Now |
| --- | --- |
| `QUAZI_STD_ROOT` | `QZ_STD_PATH` |
| `QUAZI_PRELUDE_ROOT` | `QZ_PRELUDE_PATH` |
| `QUAZI_NETBSD_SYSROOT` | `QZ_NETBSD_LIBC_PATH` |
| `QUAZI_LINKER` | `QZ_LINKER` |
| `QUAZI_TRACE` | `QZ_TRACE` |
| `QUAZI_LSP_COMMAND` (editor integrations) | `QZ_LSP_COMMAND` |

The old names are no longer read.
