# third_party

`i-slint-core/` is Slint's core package, version 1.19.1, copied from crates.io with these
changes, all to leave out what LumaCast never uses:

* `Cargo.toml`: JPEG reading (`image`) and text, pictures and compression inside SVG files
  (`resvg`) are switched off, with the matching condition in `graphics/image/svg.rs`. LumaCast's own
  icons are plain SVG shapes.
* `Cargo.toml`: the `complex-scripts` feature of `parley` is switched off. That keeps
ICU's word-splitting dictionaries for Thai, Lao, Khmer, Burmese, Chinese and Japanese out of the
app. LumaCast ships in English; text in those scripts still shows, it only wraps at spaces.

Slint is used under the GNU GPL, version 3 (see `i-slint-core/LICENSES`), like LumaCast itself,
which allows distributing it modified. When Slint is updated, copy the new version here and remove the
feature again, or drop the patch in the workspace `Cargo.toml`.

`symphonia-core/` is the core of the Symphonia sound library, version 0.5.5, used for AAC sound. One
file is changed, `src/dsp/fft.rs`: the tables for transforms larger than 1024 are left out (half a
megabyte; AAC-LC uses 512 and 64). It is under the Mozilla Public License 2.0
(https://mozilla.org/MPL/2.0/), and the changed file stays under it.
