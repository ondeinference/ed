# web-chat

Ed running a model entirely in the browser. The page talks to a Web Worker
that owns one model, compiled to `wasm32-unknown-unknown`. Nothing you type is
sent to a server. Inference runs on [vectoron](https://github.com/setoelkahfi/vectoron):
it loads the GGUF file, runs the Qwen2 forward pass and samples tokens.

## Build and run

You need `wasm-pack` and the `wasm32-unknown-unknown` target.

```bash
./build.sh
python3 -m http.server -d www 8080
```

Open <http://localhost:8080>. No bundler, npm or special headers are needed.
Cache Storage needs a secure context, which `localhost` counts as.

`vectoron` comes from its `feature/v1` branch as a git dependency (see
`Cargo.toml`). To build against a local checkout instead, change that line to
`vectoron = { path = "../../../onde-vectoron" }`.

## Deploy

The demo is published at <https://ondewebdemo.5mb.app> as a static site on
smbCloud (app `ondewebdemo`, in the Onde Inference project). It needs the `smb`
CLI 1.1.0 or newer and a prior `smb login`.

```bash
./build.sh
./deploy.sh --dry-run   # lists the files, uploads nothing
./deploy.sh             # publishes, then waits for /version.txt to match
```

`deploy.sh` ships only `index.html`, `main.js`, `worker.js`, `style.css`, the
icons, the two store badges in `badges/`, and the two files in `pkg/` that the
page loads. Each deploy is a new release, and
`/version.txt` holds the commit it was built from (`-dirty` if the tree had
uncommitted changes). The site is static and needs no special headers.

## What it downloads

Qwen 2.5 0.5B (GGUF, about 380 MB), once, on the first click of Download. It
is stored in the browser's Cache Storage for this origin, so a reload loads it
from disk without downloading again. **Remove model** in the footer deletes it.

## Phones and tablets

Loading copies the cached file into wasm memory once, and vectoron computes
with the quantized weights in place. The peak is therefore about twice the file
(the JS buffer plus the wasm copy) until the browser frees the JS buffer, so
roughly 800 MB. That figure comes from the code; it has not been profiled. The
earlier engine peaked at over 1 GB, and mobile browsers still kill the tab
around these sizes. On phones and tablets the page shows a warning instead of
starting, with a link to Siti AI in the App Store or Google Play (Onde in a
native app) and a **Try anyway** button. The same warning appears on any device
whose previous visit was killed while the model was loading.

## Speed

Inference is CPU only, single threaded, using WebAssembly SIMD. On an Apple
Silicon Mac a reply ran at 3.9 to 5.1 tokens per second, counting the prompt.
A follow-up only runs the new part of the prompt, because the conversation's
earlier tokens stay in the model's cache. Stop ends the worker and starts a new
one, so it also resets the conversation.

## Layout

- `src/lib.rs`: the wasm-bindgen API (`WebChat`).
- `src/chat.rs`: the conversation, its ChatML prompt and streaming generation.
- `src/store.rs`: downloads and caches the model and tokenizer in Cache Storage.
- `www/worker.js`: owns the wasm module and the `WebChat`.
- `www/main.js`, `index.html`, `style.css`: the UI.

This crate is excluded from the root workspace and has its own lockfile.
