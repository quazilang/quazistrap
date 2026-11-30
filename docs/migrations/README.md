# Migration guides

- [Read-only `*T` and writable `*T!`](raw-pointer-access.md)
- [Unified std API conventions (В35А)](std-api-unification.md)
- [`std.unix` is now `std.linux`](std-unix-to-linux.md)
- [Per-file type visibility](source-type-visibility.md)

- [Runtime String identity and formatting](runtime-string-abi.md)

- [Typed power and QZI14](power.md)

- [Arithmetic operand validation](arithmetic.md)

- [Stable operands and destination evaluation](operand-snapshots.md)

- [Source initialization and checked match execution](source-initialization.md)

Audience: language users maintaining existing Quazi code.

Compatibility-sensitive changes will receive a migration page here before they
are treated as stable.

- [Conditional owner cleanup](conditional-cleanup.md)
- [Loop cleanup and initializer moves](loop-cleanup.md)
- [Typed `?` failure propagation](typed-try-propagation.md)
- [Logical integer operands and canonical bools](logical-bool-results.md)
- [QZI v13 portable vtables](qzi-v13-vtables.md)
- [Safe-reference receiver ABI](reference-receiver-abi.md)
- [Migrating away from runtime `any`](runtime-any.md)
- [Migrating shared-reference code](references.md)
- [Migrating function values and closures](closures.md)
- [Migrating multi-register generic values](generic-value-shapes.md)
- [HTTP receiver ownership](http-receivers.md)
- [Owned formatting and QZI v11](owned-formatting.md)
- [QZI v7](qzi-v7.md)
- [QZI v8](qzi-v8.md)
- [QZI v10 ownership-artifact envelope](qzi-v10.md)
- [Owned text concatenation (D-035)](text-concatenation.md)
- [Zero-copy slices (D-034)](zero-copy-slices.md)
