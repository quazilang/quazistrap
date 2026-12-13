# D-042: methods without `pub` are file-private

Decided 2026-12-13 by the maintainer (question В46, answer А).

A method declared in an `impl` block without `pub` is visible only in the file
that declares it, exactly like a free function. Calling it from another file
(through a source dependency or a QZI library) is a compile error.

`free` hooks are an exception only for generated cleanup: the compiler always
runs a type's `free` hook when it destroys a value, whether or not the hook is
`pub`, and QZI interfaces always export the hook for that purpose. An explicit
call of another file's private `free` is an error like any other private
method call.

Compatibility: programs that call private methods of other files stop
compiling; std and the examples are migrated with the change.

Status: implemented 2026-12-13 (plan C14; regression
`scripts/check_method_visibility.py`). std and the examples needed no
migration: none called another file's private method.
