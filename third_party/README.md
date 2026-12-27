# third_party

`i-slint-core/` is Slint's core package, version 1.19.1, copied unchanged from crates.io except for
one line in its `Cargo.toml`: the `complex-scripts` feature of `parley` is switched off. That keeps
ICU's word-splitting dictionaries for Thai, Lao, Khmer, Burmese, Chinese and Japanese out of the
app. LumaCast ships in English; text in those scripts still shows, it only wraps at spaces.

Slint is used under the GNU GPL, version 3 (see `i-slint-core/LICENSES`), like LumaCast itself,
which allows distributing it modified. When Slint is updated, copy the new version here and remove the
feature again, or drop the patch in the workspace `Cargo.toml`.
