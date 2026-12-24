# padmap

A gamepad as a desktop pointer and keyboard on Linux, with a layer for each application and the raw
pad for games. One small Rust daemon, one strict YAML file, a JSON command line. Written for KDE
Plasma 6 on Wayland; first device a GPD WIN Mini.

Status: in development. The contract and the design rows are in [docs/DESIGN.md](docs/DESIGN.md).

```sh
padmap                 # start the daemon in the background, return the shell
padmap status          # what is active, as JSON
padmap reload          # load the edited config, get a yes or no back
padmap disable         # the pad is a plain gamepad until "padmap enable"
padmap stop
padmap check           # validate the config without the daemon
padmap resolve --app systemsettings
padmap curve --input base.pad.right_stick --at 0.1,0.5,0.9,1
padmap simulate --app firefox < events.jsonl
padmap schema
padmap devices
```

What it does that a per-device remapper does not:

- Layers per application, from KWin's own window protocol: a base layer, app layers that list only
  their changes, and `passthrough` for games, which hands the raw pad back to the game at once.
- Curves as points, expo or power functions, a radial dead zone for the pointer, an outer dead zone,
  optional smoothing, glide and edge acceleration.
- Scrolling in high-resolution wheel units at 250 Hz.
- KWin actions (`Window Close`, `Overview`) as outputs, so a button does the same thing in every app.

Example config: [examples/gpd-win-mini.yaml](examples/gpd-win-mini.yaml).

## Licence

MIT, see [LICENSE](LICENSE).
