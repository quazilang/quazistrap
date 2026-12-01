# Modules of a QZI library can be imported

Date: 2026-12-01

Audience: library authors and users.

A library whose `mod.qz` is `pub import a; pub import b;` can be used from
its `.qzi` alone as `import lib.a;`, like the source dependency. Names that
several modules export (`a.run`, `b.run`) are reached through their module
only. Interface caches written by older compilers are regenerated.
