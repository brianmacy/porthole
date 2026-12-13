# S7: login page and lock screen (throwaway spike)

Question: can our own LaunchAgent see and operate the macOS login page and lock screen on macOS 26 and newer?
Results so far: [ADR 0001](../../docs/adr/0001-login-page-capture-and-input.md).
Plan and pass criteria: [docs/m0-plan.md](../../docs/m0-plan.md), section S7.

It saves screenshots only of the login page and lock screen, never of an unlocked desktop. The default steps type
`s7` into the password field and delete it. They never press Return.

## Run it on the test Mac

Steps 2 and 3 need someone at the test Mac's screen; a hardware KVM is fine.

1. On the development Mac, build and copy: `./package/build.sh && scp -r out/S7Login minimac:`
2. On the test Mac, install: `cd ~/S7Login && sudo ./install.sh`, then allow **S7Login** under Screen & System Audio Recording and
   under Accessibility. macOS may also ask to "bypass the system private window picker", in your session and on the
   login page. Click Allow, then repeat that run, because the prompt takes the typed keys.
3. Produce the three cases, waiting about 20 seconds at each screen before logging in:
   - log out, then log in
   - lock the screen (Control-Command-Q), then unlock
   - restart, then log in (with FileVault on, you unlock the disk first, which skips the login page)
4. Collect and remove: `sudo ./uninstall.sh` moves the results to your Desktop.

Copy with `scp`, not through a browser or AirDrop. The app is not notarized, so macOS may block a copy it treats as a
download.

## Read the results

| Look at | Means |
|---|---|
| `start euid=… permissions: …` | who the agent runs as, and whether macOS granted access in that session |
| `capture failed: …` | the exact refusal from ScreenCaptureKit |
| `…-before.png` | shows the login page, so capture works; black or missing means it does not |
| `…-typed.png` | dots in the password field, so keyboard input works |
| `pointer off by …` | near 0 means pointer input works |

## Full login test

Once the basics work, put a throwaway account's password (a-z, 0-9) in a file and add these steps to
`/Library/S7Login/s7.yaml`. Never use a real password.

```yaml
  - type_file: /Library/S7Login/test-password
  - press: return
```

## S8 lock test

The same app also times the screen lock, because it already has the permissions. No `sudo` needed:

1. Copy the build to the test Mac as above.
2. There, unlocked: `open -n ~/S7Login/S7Login.app --args lock-test ~/S7Login/s8.yaml`
3. Each round shows a magenta square for 3 seconds, then locks. Unlock to start the next round.
4. Read `/Library/S7Login/out/lock-*.txt`. "showing marker" counts frames that still showed the desktop after macOS
   reported the lock; it must be 0.

Pictures are saved only of the lock screen. The rounds are set in [config/s8.yaml](config/s8.yaml).
