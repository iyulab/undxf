# Fuzzing undxf

The reader's contract is that whatever the bytes are, reading them ends with a drawing or with an error -- never with a panic, never by running on, never by reserving memory the input does not justify. These [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) targets try to break that.

| Target | What it feeds | Why |
|---|---|---|
| `read_bytes` | whole files, through the call a consumer makes | the encoding choice, the binary-file refusal and every section |
| `read_str` | any text | the pair splitter and the section readers on text that is not a file's own bytes |

## Running

```sh
rustup toolchain install nightly --profile minimal
cargo install cargo-fuzz
cargo fuzz run read_bytes -- -max_total_time=300 -rss_limit_mb=2048 -timeout=10
```

On Windows the sanitizer runtime (`clang_rt.asan_dynamic-x86_64.dll`, from the Visual Studio "C++ AddressSanitizer" component) has to be on `PATH`, and the nightly toolchain has to be the MSVC one.

## Seeds

Seeds are real `.dxf` files; they are not part of this repository. Put them in `fuzz/corpus/read_bytes/` (and `fuzz/corpus/read_str/`).

## A crash

`cargo fuzz run` writes the failing input to `fuzz/artifacts/<target>/`. Reproduce it with `cargo fuzz run <target> fuzz/artifacts/<target>/<file>`, then turn it into a test in `tests/` before fixing it.
