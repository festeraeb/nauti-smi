# <img src="assets/logo.png" alt="CESARops logo" width="64" align="center"> Nauti-smi

Monitor for NVIDIA and AMD cards and the models they serve, and switchboard for NVIDIA cards on [nvdriver](https://github.com/nvdriver/nvdriver) (`nvidia_rs`). Cards of other makers are shown too, through the [all-smi](https://crates.io/crates/all-smi) library.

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

## AMD cards
- Read from the kernel's `amdgpu` driver. ROCm is not needed.
- Temperature is the edge sensor, or the junction sensor on cards without one.
- PCIe is the link of the slot. Many cards have a PCIe switch on board, and the chip itself reports the link behind it, which can be faster.
- View only: `settings`, `switch` and `best` are for NVIDIA cards.

## Models served by Lemonade
- A [Lemonade](https://github.com/lemonade-sdk/lemonade) server on this machine is found by itself. Each engine it runs is shown with the model name you ask Lemonade for.
- Lemonade on another machine: `--engine http://HOST:13305`. It lists the loaded models and whether they are busy. For tokens per second, run nauti-smi on that machine.
- If Lemonade needs an API key, put it in `NAUTI_ENGINE_KEY`.
- Cloud models are left out, because no card here runs them.

## Tokens per second
- llama.cpp: from `/slots` while it writes, else from `/metrics`. vLLM, SGLang and TGI: from `/metrics`.
- Engines on this machine are found by themselves; `--engine URL` adds others. `NAUTI_ENGINE_KEY` holds an API key.
- Tokens per joule = tokens per second / watts of the cards the engine uses. The whole card counts, idle power included.
- An engine without a counter is listed with empty rates. `bench` can still time it.

## Best driver for this machine

`nauti-smi best` measures setups (a driver with its settings) and uses the fastest one. The setups are in `/etc/nauti-smi/setups.json`, which only root may write:

```json
{ "url": "http://127.0.0.1:8001", "fallback": "stock", "margin": 0.02,
  "setups": {
    "stock": { "about": "NVIDIA's driver", "cards": { "0000:01:00.0": "nvidia" } },
    "rust":  { "about": "nvidia_rs", "cards": { "0000:01:00.0": "nvidia_rs" },
               "on":  "nauti-smi switch rust 0000:01:00.0 --module /opt/nvidia_rs.ko --yes",
               "off": "nauti-smi switch stock 0000:01:00.0 --yes" } } }
```

- `best test stock rust` switches, sends real requests and writes down how fast each one reads and writes. Without a name it measures the setup in use.
- `best` shows the numbers and the choice: the least time for 1000 tokens read and 250 written, and only if it beats the fallback by the margin.
- `best apply` switches to the choice and asks the engine one question. If that fails, the cards go back to the fallback. Run it from a systemd unit at start, with `best leave` as its `ExecStop`.
- A setup is set aside until it is tested again when its check fails, when the machine goes down during the switch, or when it goes down twice in a week while the setup is in use. Numbers from another kernel do not count.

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
- 2026-12-31: two Radeon Instinct MI25 and a Radeon RX 6700 XT on Linux 7.3 (`amdgpu`), compared with the values in sysfs. Lemonade 2027.1 with llama.cpp and other engines, on the same machine and on another one.
- On `nvidia_rs` the P100 gave no power reading, and the GTX 1070 gave no memory use (the stock driver ran a second card in that machine).

MIT license. The logo belongs to CESARops.
