#!/bin/bash
# Send an app or a disk image to Apple's notary, wait for the answer and staple the ticket to it. Usage: notarize.sh FILE
# The environment has the App Store Connect API key: NOTARY_KEY (its text), NOTARY_KEY_ID and NOTARY_ISSUER_ID.
set -euo pipefail
FILE=$1
: "${NOTARY_KEY:?}" "${NOTARY_KEY_ID:?}" "${NOTARY_ISSUER_ID:?}"
notary() { xcrun notarytool "$@" --key "$WORK/key.p8" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER_ID"; }

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
# notarytool reads it only from a file. Only this user can enter the folder, and it is gone when this ends.
printf '%s' "$NOTARY_KEY" > "$WORK/key.p8"
unset NOTARY_KEY
SEND=$FILE
if [[ -d $FILE ]]; then
    # The notary takes a disk image, a zip or an installer, not a folder.
    SEND=$WORK/$(basename "$FILE").zip
    ditto -c -k --keepParent "$FILE" "$SEND"
fi
notary submit "$SEND" --wait --timeout 40m --output-format json > "$WORK/answer.json"
STATUS=$(plutil -extract status raw -o - "$WORK/answer.json")
ID=$(plutil -extract id raw -o - "$WORK/answer.json")
if [[ $STATUS != Accepted ]]; then
    echo "Apple's notary answered \"$STATUS\" for $FILE (submission $ID). Its log:" >&2
    notary log "$ID" >&2
    exit 1
fi
# Apple's servers sometimes need a moment before they hand out the ticket that they have just made.
for try in 1 2 3 4 5 6; do
    xcrun stapler staple "$FILE" && exit
    echo "No ticket yet (try $try of 6)" >&2
    sleep 20
done
echo "Apple has accepted $FILE, but its ticket could not be fetched" >&2
exit 1
