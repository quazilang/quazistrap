# Example: 07-no-standard-library

A minimal "Hello, World!" using only an intrinsic syscall.

## Running

```bash
qz build -o minimal-hw
./minimal-hw
```

## Features shown

- `@intrinsic("quazi.write")` wrapper around the raw write syscall, declared
  `unsafe fn` (required outside the standard library) and called in `unsafe`
- No `std` imports — smallest possible binary
- Direct syscall via `unsafe { write(1, "Hello, World!\n", 14); }`
