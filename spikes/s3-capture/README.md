# S3: screen capture without a monitor (throwaway spike)

Question: does ScreenCaptureKit deliver what we need on a headless Mac, and is a dummy plug or a virtual display better?
Results: [ADR 0005](../../docs/adr/0005-headless-display.md). Plan: [docs/m0-plan.md](../../docs/m0-plan.md), section S3.

On each display it measures a static screen, small changes, the delay from drawing to our callback, the frame rate under motion, and
whether the reported changed areas cover every changed pixel. It covers the screen with its own test window, saves
numbers only, and runs only in the throwaway account.

Some virtual displays are mirrored on the attached one, so its picture can be compared by eye. With nothing attached,
set `physical: false` and remove the mirrored ones.

The virtual displays use private CoreGraphics classes (`CGVirtualDisplay`). macOS may change them at any time.

## Run it on the test Mac

1. Build and copy: `./package/build.sh && scp -r out/S3Capture minimac:`
2. Log in as `s7test` on the test Mac's screen. From an admin account, over SSH: `cd ~/S3Capture && sudo ./install.sh`
3. On the test Mac's screen, allow **S3Capture** under Screen & System Audio Recording.
4. Start a run: `touch /Library/S3Capture/start`. It takes about 40 minutes. Results go to `/Library/S3Capture/out`.

Later builds need no sudo: copy the app and `s3.yaml` over the ones in `/Library/S3Capture`.
To remove everything: `sudo ./uninstall.sh`.
