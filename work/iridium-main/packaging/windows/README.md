# Iridium Windows `.exe` Setup

Builds `iridium-<version>-x86_64-setup.exe` using [Inno Setup 6](https://jrsoftware.org/isinfo.php).

The installer:
- Installs `ir.exe` to `%LOCALAPPDATA%\Programs\Iridium\bin` and adds it to `PATH`
- Installs `docs\` and `examples\`
- Auto-creates the **VS Code** extension in `%USERPROFILE%\.vscode\extensions\iridium-lang.iridium-<version>`
- Auto-creates the **Zed** extension in `%LOCALAPPDATA%\Zed\extensions\installed\iridium`

## Build locally

```powershell
python packaging/windows/build-setup.py --out dist
```
