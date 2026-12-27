# <img src="assets/logo.png" alt="CESARops logo" width="64" align="center"> Nauti-smi

Monitor and switchboard for NVIDIA cards on [nvdriver](https://github.com/nvdriver/nvdriver) (`nvidia_rs`) and on the stock driver. Cards of other makers are shown too, through the [all-smi](https://crates.io/crates/all-smi) library.

![The Buick '73 design with a GTX 1070 on nvidia_rs and an RTX 2060 SUPER on the stock driver](docs/buick.png)

| Command | What it does |
|---|---|
| `nauti-smi` | live terminal view; Tab opens the settings |
| `nauti-smi show [--json]` | one reading |
| `nauti-smi web [--control]` | web page with graphs on 127.0.0.1:9177, JSON at `/api/now`, Prometheus at `/metrics` |
| `nauti-smi bench http://127.0.0.1:8001` | times one real request: tokens per second, power, tokens per joule |
| `nauti-smi settings [--all]` | every setting of the loaded driver, with its explanation |
| `nauti-smi set gp10x_boost3_power_w 120` | changes a setting while the driver runs |
| `nauti-smi profile save quiet`, `profile apply quiet` | keeps a set of settings |
| `nauti-smi switch rust 0`, `switch stock 0` | moves a card between the drivers; shows the commands, runs them only with `--yes` |

## Install
```
cargo install --git https://github.com/festeraeb/nauti-smi
```
Run it as root to see which engine uses which card and to change settings.

## Tokens per second
- llama.cpp: from `/slots` while it writes, else from `/metrics`. vLLM, SGLang and TGI: from `/metrics`.
- Engines on this machine are found by themselves; `--engine URL` adds others. `NAUTI_ENGINE_KEY` holds an API key.
- Tokens per joule = tokens per second / watts of the cards the engine uses. The whole card counts, idle power included.
- An engine without a counter is listed with empty rates. `bench` can still time it.

## Designs
The web page has four designs: Plain, Buick '73, Ship's bridge and Shipwreck. Pick one at the top right. They come from our [Nauti-Monitor](https://github.com/festeraeb/Nauti-Monitor) dash.

| Ship's bridge | Shipwreck |
|---|---|
| ![Ship's bridge](docs/bridge.png) | ![Shipwreck](docs/shipwreck.png) |

A dial without a fixed limit (tokens per second, clock) uses the highest value on the page as its full scale. Red starts at 83 °C and above the power limit.

## Good to know
- A reading that the driver does not give stays empty. Nothing is estimated.
- `nvidia_rs` starts its sensors when the first program opens the card.
- `switch` stops when a program or a screen uses the card, and at the first command that fails.
- Settings that can corrupt memory or hang a card need `--force`, and only on the command line.
- `web --control` prints an address with a token. Without the token the page can only look.

## Tested
2026-12-27, Linux 7.0.

- Tesla P100 in a VM: switched stock -> `nvidia_rs` -> stock -> `nvidia_rs`, readings under a CUDA load, a live setting changed and read back.
- GTX 1070 on `nvidia_rs`: readings under a CUDA load.
- Quadro P1000, GTX 1070 and RTX 2060 SUPER on the stock driver. The last two were compared with `nvidia-smi`.
- Tokens per second: llama.cpp only. vLLM, SGLang and TGI are read by the names of their counters and were not tried on a running server.
- On `nvidia_rs` the P100 gave no power reading, and the GTX 1070 gave no memory use (the stock driver ran a second card in that machine).

MIT license. The logo belongs to CESARops.
