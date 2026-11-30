# Editor support for Cremona

Syntax highlighting definitions for the three Cremona source extensions:
`.cremona`, `.vv`, and `.vvt`. The rules mirror the lexer/token list in
`crates/cremona_core/src/token.rs` and `lexer.rs`.

Coverage includes Vim/Neovim, nano, VS Code (and compatible forks), Notepad++,
Visual Studio 2022, JetBrains IDEs, Sublime Text, and Zed.

These are highlighting definitions only. They do not add language servers,
completions, or compilation support.

## Contents

| Editor | Files |
| --- | --- |
| Vim / Neovim | `vim/syntax/cremona.vim`, `vim/ftdetect/cremona.vim` |
| GNU nano | `nano/cremona.nanorc` |
| VS Code | `vscode/package.json`, `vscode/syntaxes/cremona.tmLanguage.json`, `vscode/language-configuration.json` |
| Notepad++ | `notepadpp/cremona.xml` |
| Visual Studio 2022 | `visualstudio/CremonaLanguage.csproj`, `visualstudio/Grammars/cremona.tmLanguage.json`, `visualstudio/cremona.pkgdef` |
| JetBrains IDEs | `jetbrains/cremona/package.json`, `jetbrains/cremona/language-configuration.json`, `jetbrains/cremona/syntaxes/cremona.tmLanguage.json` |
| Sublime Text | `sublime/cremona.sublime-syntax` |
| Zed | `zed/extension.toml`, `zed/languages/cremona/`, `zed/tree-sitter-cremona/` |

Cursor and VSCodium can install the VS Code extension directly. Neovim uses
the Vim files. All JetBrains IDEs that ship the TextMate Bundles plugin can
import the JetBrains bundle.

## Vim / Neovim

With `syntax on` and `filetype on` in your vimrc:

```sh
# Vim
mkdir -p ~/.vim/syntax ~/.vim/ftdetect
cp vim/syntax/cremona.vim ~/.vim/syntax/
cp vim/ftdetect/cremona.vim ~/.vim/ftdetect/

# Neovim
mkdir -p ~/.config/nvim/syntax ~/.config/nvim/ftdetect
cp vim/syntax/cremona.vim ~/.config/nvim/syntax/
cp vim/ftdetect/cremona.vim ~/.config/nvim/ftdetect/
```

Manual override for a buffer: `:setfiletype cremona`.

Scripts with no recognised extension can be detected by a shebang. Add this
to `~/.vim/scripts.vim` (or `~/.config/nvim/scripts.vim`):

```vim
if getline(1) =~ '^#!.*\<cremona\>'
  setfiletype cremona
endif
```

## GNU nano

Add one line to `~/.nanorc` (or `~/.config/nano/nanorc`,
`$XDG_CONFIG_HOME/nano/nanorc`):

```nanorc
include /absolute/path/to/cremona/editors/nano/cremona.nanorc
```

The syntax name is `cremona` and it matches `.cremona`, `.vv`, and `.vvt`
files, plus `#!/usr/bin/env cremona` headers. Check with
`nano --rcfile=<that file> -z`.

## VS Code

Install locally by copying or symlinking the `vscode` directory into the
extension folder, then reload the window:

```sh
mkdir -p ~/.vscode/extensions
cp -r vscode ~/.vscode/extensions/cremona-language
code .
```

To build a VSIX instead, run `npm install -g @vscode/vsce` and
`vsce package` inside `vscode/`, then:

```sh
code --install-extension cremona-language-0.1.0.vsix
```

Use **Developer: Inspect Editor Tokens and Scopes** to debug a scope.

## Notepad++

Copy the UDL definition to your Notepad++ user-defined language folder and
restart Notepad++:

```powershell
copy notepadpp\cremona.xml "$env:APPDATA\Notepad++\userDefineLangs\cremona.xml"
```

Then select **Language → User Defined → Cremona** if it is not picked up from
the `.cremona`, `.vv`, or `.vvt` extension.

## Visual Studio 2022

Open `visualstudio/CremonaLanguage.csproj` in Visual Studio with the **Visual
Studio extension development** workload installed, build it, and install the
resulting `bin/Release/CremonaLanguage.vsix`. See `visualstudio/README.md` for
details.

## JetBrains IDEs

Enable the bundled **TextMate Bundles** plugin, then go to
**Settings → Editor → TextMate Bundles**, click **+**, and select
`editors/jetbrains/cremona`. This works in IntelliJ IDEA, PyCharm, WebStorm,
Rider, CLion, RustRover, and similar IDEs.

## Sublime Text

Copy the syntax definition into the Sublime `User` package:

```sh
cp sublime/cremona.sublime-syntax \
  "$HOME/.config/sublime-text/Packages/User/"
```

Then choose **View → Syntax → Cremona** for a file if automatic detection does
not apply.

## Zed

Run `zed: install dev extension` and select the `editors/zed` directory. Zed
uses the bundled Tree-sitter grammar in `zed/tree-sitter-cremona/`; see
`zed/README.md` for repository/revision notes.

## Notes

- Contextual words (`mode`, `prelude`, `module`, `import`, `asm`, `rust`,
  `kotlin`) are highlighted only where they have special meaning, because
  some are still valid ordinary identifiers elsewhere.
- nano uses POSIX extended regexes: no lookahead/lookbehind, `\<` and `\>` for
  word boundaries. Colouring is applied in file order, with later rules able
  to recolour earlier matches.
- VS Code, Visual Studio, and JetBrains use the same TextMate/Oniguruma
  grammar. It declares standard scope names and `fileTypes`, so existing
  themes colourise it without changes.
- Sublime uses a native `.sublime-syntax` context machine; Zed uses a small
  Tree-sitter token grammar. Both mirror the same Cremona token inventory.

Refer to `LICENSE` before redistributing these files.
