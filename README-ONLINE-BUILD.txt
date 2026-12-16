ONLINE WINDOWS BUILD (no Rust installation required on your PC)

1. Create/sign in to a GitHub account.
2. Create a NEW private repository.
3. Extract this ZIP and upload all files/folders inside firemin-rust-gui
   to the repository root. Make sure .github/workflows/build-windows.yml
   is included. GitHub may hide .github in some upload dialogs; use the
   web editor or GitHub Desktop if necessary.
4. Open the repository's Actions tab.
5. Select "Build Firemin-RS for Windows" and click "Run workflow".
6. Wait for the run to finish successfully.
7. Open the completed run and download the artifact named
   firemin-rs-windows-x64. Extract it to get firemin-rs.exe.

This workflow compiles on a GitHub-hosted Windows machine. The executable
has not been compiled or runtime-tested by the authoring environment.
