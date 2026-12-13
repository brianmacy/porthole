# S7: login page and lock screen (throwaway spike)

Question: can our own LaunchAgent see and operate the macOS login page and lock screen on macOS 26 and newer?
Results so far: [ADR 0001](../../docs/adr/0001-login-page-capture-and-input.md).
Plan and pass criteria: [docs/m0-plan.md](../../docs/m0-plan.md), section S7.

It saves screenshots only of the login page, never of an unlocked desktop. Use a throwaway Standard account called
`s7test` with a password of only a-z and 0-9. Never use a real password.

## Run it on the test Mac

Steps 2 to 5 need someone at the test Mac's screen; a hardware KVM is fine.

1. On the development Mac, build and copy: `./package/build.sh && scp -r out/S7Login minimac:`
2. On the test Mac, install: `cd ~/S7Login && sudo ./install.sh`. It asks for the password of `s7test` and saves it where
   only root and `s7test` can read it. Then allow **S7Login** under Screen & System Audio Recording and under
   Accessibility. macOS may also ask to "bypass the system private window picker", in each account and on the login
   page. Click Allow; the prompt takes typed keys, so repeat that run.
3. Log in to `s7test` once by hand first, to get past Apple's setup screens.
4. **S8 lock test:** log in as `s7test`. It locks and unlocks by itself 100 times, about 10 minutes, and ends locked.
5. **S7 login test:** unlock, then log out of `s7test`. It logs back in by itself, once.
6. Collect and remove: `sudo ./uninstall.sh` moves the results to your Desktop and deletes the saved password.

Copy with `scp`, not through a browser or AirDrop. The app is not notarized, so macOS may block a copy it treats as a
download.

To check only the capture filter, in any account and without locking:
`open -n ~/S7Login/S7Login.app --args lock-test ~/S7Login/s8-filter-check.yaml`

## Read the results

| File | Look at | Means |
|---|---|---|
| `log-*.txt` | `start euid=… permissions: …` | who the agent runs as, and whether macOS granted access in that session |
| | `capture failed: …` | the exact refusal from ScreenCaptureKit |
| | `pointer off by …` | near 0 means pointer input works |
| | `screen=Unlocked` after the steps | our input logged in |
| `lock-*.txt` | `display_leaks` | desktop frames after macOS reported the lock, capturing the whole display |
| | `filtered_leaks` | desktop frames capturing only the lock screen's windows; must be 0 |
| | `total: …` | the summary for the pass criteria |
