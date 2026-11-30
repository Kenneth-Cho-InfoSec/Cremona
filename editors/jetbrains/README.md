# JetBrains IDEs Cremona syntax support

IntelliJ IDEA, PyCharm, WebStorm, Rider, CLion, RustRover, and other JetBrains
IDEs can import Visual Studio Code extensions as TextMate bundles. This folder
is a minimal VS Code-style bundle using the shared Cremona grammar.

## Install

1. Make sure the bundled **TextMate Bundles** plugin is enabled
   (`Settings | Plugins`).
2. Go to `Settings | Editor | TextMate Bundles`.
3. Click **+** and select `editors/jetbrains/cremona` from this repository.

Files with `.cremona`, `.vv`, or `.vvt` extensions are then highlighted by the
shared `source.cremona` grammar. No restart is normally required, but reopen
any already-open files if highlighting does not refresh.

## Files

- `cremona/package.json` — VS Code language contribution used by JetBrains to
  locate extensions and grammar files.
- `cremona/language-configuration.json` — comments and bracket settings copied
  from `../vscode`.
- `cremona/syntaxes/cremona.tmLanguage.json` — TextMate grammar copied from
  `../vscode`.

If you change the grammar in `../vscode`, copy it again before re-importing:

```sh
cp ../vscode/syntaxes/cremona.tmLanguage.json cremona/syntaxes/cremona.tmLanguage.json
```

This is highlighting only; it does not add a JetBrains language plugin,
completions, or compilation support. Refer to the repository `LICENSE` before
redistributing these files.
