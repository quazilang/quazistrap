# Methods without `pub` are file-private (D-042)

Date: 2026-12-13 (plan item C14)

An inherent method declared without `pub` can now be called only in the file
that declares it, like a free function. A call from another file, through a
value (`s.secret()`), the type (`Sq.make()`) or a generic struct, is S04
"method `Sq.secret` is private to its file; declare it `pub fn` to call it
from another file". Trait impl methods are unaffected. A private `free` hook
still runs whenever the compiler destroys the value; an explicit call of it
from another file is S04. QZI libraries never exported private methods.

Migration: std and the examples had no such calls.

Regression: `scripts/check_method_visibility.py`.
