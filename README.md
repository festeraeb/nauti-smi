# nvrs-top

Monitor and switchboard for NVIDIA cards on [nvdriver](https://github.com/nvdriver/nvdriver) (`nvidia_rs`) and on the stock driver. Cards of other makers are shown too, through the [all-smi](https://crates.io/crates/all-smi) library.

| Command | What it does |
|---|---|
| `nvrs-top` | live terminal view; Tab opens the settings |
| `nvrs-top show [--json]` | one reading |
| `nvrs-top web [--control]` | web page with graphs on 127.0.0.1:9177, JSON at `/api/now`, Prometheus at `/metrics` |
| `nvrs-top bench http://127.0.0.1:8001` | times one real request: tokens per second, power, tokens per joule |
| `nvrs-top settings [--all]` | every setting of the loaded driver, with its explanation |
| `nvrs-top set gp10x_boost3_power_w 120` | changes a setting while the driver runs |
| `nvrs-top profile save quiet`, `profile apply quiet` | keeps a set of settings |
| `nvrs-top switch rust 0`, `switch stock 0` | moves a card between the drivers; shows the commands, runs them only with `--yes` |

Run it as root to see which engine uses which card and to change settings.

## Tokens per second
- llama.cpp: from `/slots` while it writes, else from `/metrics`. vLLM, SGLang and TGI: from `/metrics`.
- Engines on this machine are found by themselves; `--engine URL` adds others. `NVRS_ENGINE_KEY` holds an API key.
- Tokens per joule = tokens per second / watts of the cards the engine uses. The whole card counts, idle power included.
- An engine without a counter is listed with empty rates. `bench` can still time it.

## Good to know
- A reading that the driver does not give stays empty. Nothing is estimated.
- `nvidia_rs` starts its sensors when the first program opens the card.
- `switch` stops when a program or a screen uses the card, and at the first command that fails.
- Settings that can corrupt memory or hang a card need `--force`, and only on the command line.
- `web --control` prints an address with a token. Without the token the page can only look.

## Tested
2026-12-27, Linux 7.0: Tesla P100 in a VM, switched stock -> `nvidia_rs` -> stock -> `nvidia_rs`, readings under a CUDA load, a live setting changed and read back. On the stock driver: Quadro P1000, GTX 1070, RTX 2060 SUPER; readings compared with `nvidia-smi` on the last two. vLLM, SGLang and TGI are read by the names of their counters and were not tried on a running server.

MIT license.
