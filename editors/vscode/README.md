# RslPython for VS Code

Support for [RslPython](https://github.com/Raasaal511/RslPython), files `.rspy`:

- highlighting, indentation, folding, and snippets (`def`, `dataclass`, `webapp`, `route`, `test`)
- type errors in the editor when a file is opened or saved
- a button that runs the current file, and commands for tests and the interactive mode

The extension needs the `rslpython` command. It looks in `PATH`, `~/.local/bin`, and `~/.cargo/bin`
(on Windows also in `%LOCALAPPDATA%\Programs\rslpython`). Another place can be set in
`rslpython.executablePath`.

| Setting | Default | Meaning |
| --- | --- | --- |
| `rslpython.executablePath` | empty | Full path to the executable |
| `rslpython.checkOnSave` | `true` | Check types when a file is opened or saved |

Completion, go to definition, and debugging are not supported yet.

## Build and install

Node.js 20 or newer is needed. In this folder:

```bash
npm test
npm run package
code --install-extension rslpython-0.1.0.vsix
```
