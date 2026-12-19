# Local Python for Agent Skills

Minutus uses a dedicated Python environment for local skill scripts on Apple
Silicon macOS. The qualified native tools are Homebrew Python 3.11.12 and
Poppler 25.04.0 at their versioned paths under `/opt/homebrew/Cellar`. The
signed worker verifies the reviewed native binaries and checks the Python and
PDF library versions before running a skill script. Other toolchain versions
require separate qualification.

With those native tools installed, set up the skill environment in Terminal:

```sh
/opt/homebrew/Cellar/python@3.11/3.11.12/bin/python3.11 -m venv "$HOME/.minutus/skill-python"
"$HOME/.minutus/skill-python/bin/python" -m pip install 'pypdf==7.4.0' 'pdf2image==1.17.1' 'Pillow==13.0.0'
```

For the maintainer's PDF qualification fixture, also install `reportlab==5.1.3`
in the environment used to stage the release worker.

If a skill reports a missing import, use the publisher's verified package name
and supported version. The Python import and the package published for `pip`
can have different names. Install only the publisher-documented dependency
in the Minutus environment. The manual command has this form:

```sh
"$HOME/.minutus/skill-python/bin/python" -m pip install 'VERIFIED_PACKAGE==VERSION'
```

Try your request again after installation, or ask Minutus to proceed without
the skill. The worker runs offline and does not install packages itself.
