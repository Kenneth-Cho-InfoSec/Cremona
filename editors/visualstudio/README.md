# Visual Studio 2022 Cremona syntax support

This VSIX registers the shared Cremona TextMate grammar and language
configuration with Visual Studio. It provides highlighting, comment toggling,
bracket matching, and basic indentation for `.cremona`, `.vv`, and `.vvt`
files. It does not add a compiler or language server.

## Build and install

1. Install the **Visual Studio extension development** workload.
2. Open `CremonaLanguage.csproj` in Visual Studio 2022.
3. Build the project (`Release` is fine). The VSIX is written to
   `bin/Release/CremonaLanguage.vsix`.
4. Double-click the VSIX or run:

   ```powershell
   devenv /installvsix CremonaLanguage.vsix
   ```

5. Restart Visual Studio if prompted.

## Files

- `Grammars/cremona.tmLanguage.json` — TextMate grammar copied from `../vscode`.
- `cremona-language-configuration.json` — comments, brackets, folding,
  indentation, and word pattern.
- `cremona.pkgdef` — registers the grammar repository, maps `source.cremona`
  to the language configuration, and assigns file icons.
- `source.extension.vsixmanifest` — VSIX metadata and asset list.

If you change the grammar in `../vscode`, copy it again into `Grammars/` before
rebuilding:

```sh
cp ../vscode/syntaxes/cremona.tmLanguage.json Grammars/cremona.tmLanguage.json
```

Refer to the repository `LICENSE` before redistributing the built VSIX.
