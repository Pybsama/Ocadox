# Good first issues

Small, self-contained pieces of work. Each one names where to start and links
to its issue on GitHub. Comment on the issue to say you're taking one.

- **Intel Arc GPUs in the monitor** ([#1](https://github.com/kennethyork/Ocadox/issues/1)). Read `xpu-smi` (or the i915/xe sysfs files) in `crates/ocadox-core/src/hw/gpu.rs`, the same shape as the AMD reader. Add a parser test with a captured output.
- **AMD power cap** ([#2](https://github.com/kennethyork/Ocadox/issues/2)). `crates/ocadox-core/src/hw/powercap.rs` sets Nvidia's power limit with `nvidia-smi -pl`; add the AMD equivalent (`rocm-smi --setpoweroverdrive`, or `power1_cap` in sysfs).
- **More language servers** ([#3](https://github.com/kennethyork/Ocadox/issues/3)). Add Java (`jdtls`), Ruby (`ruby-lsp`), C# (`csharp-ls`) or Kotlin to `SERVERS` in `crates/ocadox-core/src/lsp.rs` and check `lookup` against a tiny project.
- **More lockfiles for offline docs** ([#4](https://github.com/kennethyork/Ocadox/issues/4)). `crates/ocadox-core/src/docs.rs` reads Cargo, npm, Python virtualenvs, Composer and Go. Add `pnpm-lock.yaml`, `yarn.lock`, `poetry.lock` or `Gemfile.lock`.
- **Model presets for 8 GB and 12 GB cards** ([#5](https://github.com/kennethyork/Ocadox/issues/5)). `config/models.3090.json` is tuned for 24 GB. Measure a lineup with `ocadox bench mine` on a smaller card and add it, with the scores you got.
- **A Neovim plugin** ([#6](https://github.com/kennethyork/Ocadox/issues/6)). The VS Code extension in `editors/vscode/extension.js` is about 400 lines against a small HTTP API (`ocadox serve`). The same calls from Lua would cover start task, show changes, accept/reject.
- **Commands pane: cursor movement** ([#7](https://github.com/kennethyork/Ocadox/issues/7)). `termWrite` in `ui/app.js` handles colours and `\r` in the Commands pane. Handle `\x1b[K` (clear to end of line) and `\x1b[nA` (cursor up) so progress output from npm and pip looks right. The terminal tabs already use xterm.js.
- **Translations of the setup wizard text** ([#8](https://github.com/kennethyork/Ocadox/issues/8)). Strings are in `ui/index.html` and `ui/app.js`; start by pulling the wizard's into one object.
