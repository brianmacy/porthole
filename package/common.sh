# Shared names and steps for these scripts. They source this file and use what it sets.
# shellcheck shell=bash disable=SC2034
APP_NAME="Porthole Host"
VIEWER_NAME=Porthole
AGENT_ID=io.github.brianmacy.remote-desktop-agent
DAEMON_ID=io.github.brianmacy.rdd
SSH_ID=io.github.brianmacy.rd-ssh
ROOT=/Library/RemoteDesktop
# Only the service runs as this user, which nobody can log in as.
SERVICE_USER=_porthole
AGENT_LOG=$ROOT/log/agent.log
AGENT_PLIST=/Library/LaunchAgents/$AGENT_ID.plist
DAEMON_PLIST=/Library/LaunchDaemons/$DAEMON_ID.plist
SSH_PLIST=/Library/LaunchDaemons/$SSH_ID.plist
# Runs as root, so nobody else may be able to replace it.
SSH_HELPER=/Library/PrivilegedHelperTools/$SSH_ID
# macOS's own settings against restarting from the login page and from the Apple menu.
LOGIN_SETTINGS=/Library/Preferences/com.apple.loginwindow
NO_RESTART=({RestartDisabled,ShutDownDisabled}{,WhileLoggedIn} SleepDisabled)

# User ids of everybody who is logged in on the Mac, whether on its screen or not.
logged_in() { ps -axo uid=,comm= | awk '$2 ~ /\/loginwindow$/ && $1 != 0 { print $1 }' | sort -u; }

is_loaded() { launchctl print "$1" &>/dev/null; }

stop_all() {
    local service
    for service in "system/$DAEMON_ID" "system/$SSH_ID" $(logged_in | sed "s|.*|gui/&/$AGENT_ID|"); do
        if is_loaded "$service"; then
            launchctl bootout "$service"
            # It goes on in the background, and starting again before the end fails.
            while is_loaded "$service"; do sleep 0.2; done
        fi
    done
}

# Older versions let the agents add to their log themselves, and nothing else be done with it until this.
unlock_log() { if [[ -e $AGENT_LOG ]]; then chflags nouappnd "$AGENT_LOG"; fi; }

# Nobody but root may change what is in here, or the agent refuses its settings.
make_root_folder() {
    mkdir -p "$ROOT"
    chown root:wheel "$ROOT"
    # An access control list could let others in, whatever the mode says.
    chmod -N "$ROOT"
    chmod 755 "$ROOT"
}

# Needs the service's user id.
write_agent_settings() {
    rm -f "$ROOT/agent.yaml"
    sed "s/uid: 501 /uid: $1 /" agent.yaml > "$ROOT/agent.yaml"
    chown root:wheel "$ROOT/agent.yaml"
    chmod 644 "$ROOT/agent.yaml"
}

# Gives the service its two folders, with the user id of the service. Root changes what is in them only while they are not the
# service's: it can put other names of root's files there (hard links), and would be given those files too.
give_service_folders() {
    local folder group
    for folder in keys state; do
        # New files get the group of their folder, and the service lets that group read its status.
        group=wheel
        if [[ $folder == state ]]; then group="admin"; fi
        if [[ $(stat -f %u "$ROOT/$folder") != "$1" ]]; then
            # What belonged to an administrator before the service had a user of its own. The folder itself comes last, so that
            # the next try does the rest if something goes wrong. Files with more than one link stay as they are, and are only
            # named. The service may have chosen the names, so whatever is not plain ASCII is written as its number.
            find "$ROOT/$folder" -depth \( -type f -links +1 -print0 -o -exec chown -h "$1:$group" {} + \) | {
                LC_ALL=C
                while IFS= read -r -d '' file; do
                    printf 'Left as it is, because it has more than one link: %q\n' "$file"
                done
            }
        fi
        chown "$1:$group" "$ROOT/$folder"
    done
    chmod 700 "$ROOT/keys"
    # The agents of all users connect to a socket in there. The files are only for their owner, who changes that itself.
    chmod 711 "$ROOT/state"
    (cd "$ROOT" && sudo -u "$SERVICE_USER" find state -type f -user "$SERVICE_USER" -exec chmod 600 {} +)
}

allow_restarts() {
    local setting
    for setting in "${NO_RESTART[@]}"; do
        if defaults read "$LOGIN_SETTINGS" "$setting" &>/dev/null; then
            defaults delete "$LOGIN_SETTINGS" "$setting"
        fi
    done
}

block_restarts() {
    local setting
    for setting in "${NO_RESTART[@]}"; do
        defaults write "$LOGIN_SETTINGS" "$setting" -bool true
    done
}

# Keeps the keys and the settings.
turn_off() {
    stop_all
    rm -f "${AGENT_PLIST:?}" "${DAEMON_PLIST:?}" "${SSH_PLIST:?}" "${SSH_HELPER:?}"
    allow_restarts
}

# macOS keeps 450 to 499 for users like this one.
free_uid() {
    local uid used
    used=$(dscl . -list /Users UniqueID | awk '{ print $2 }')
    for uid in {499..450}; do
        if ! grep -qx "$uid" <<<"$used"; then echo "$uid"; return; fi
    done
    echo "no free user id for $SERVICE_USER" >&2
    return 1
}

make_service_user() {
    local user=/Users/$SERVICE_USER uid
    if id -u "$SERVICE_USER" &>/dev/null; then return; fi
    uid=$(free_uid)
    dscl . -create "$user"
    dscl . -create "$user" RealName "$VIEWER_NAME"
    dscl . -create "$user" IsHidden 1
    dscl . -create "$user" Password '*'
    dscl . -create "$user" UserShell /usr/bin/false
    dscl . -create "$user" NFSHomeDirectory /var/empty
    # The group “nobody”, which has no files.
    dscl . -create "$user" PrimaryGroupID -2
    # Last, because the user does not count as made without it.
    dscl . -create "$user" UniqueID "$uid"
    # macOS may go on saying for a moment that there is no such user.
    dscacheutil -flushcache
    id -u "$SERVICE_USER" >/dev/null
}

remove_service_user() {
    if dscl . -read "/Users/$SERVICE_USER" &>/dev/null; then dscl . -delete "/Users/$SERVICE_USER"; fi
}

# The login page starts agents only when it appears itself. Nobody is logged in there, so nothing is lost.
restart_login_page() {
    if [[ $(stat -f %u /dev/console) == 0 ]]; then
        pkill -u 0 -x loginwindow || echo "the login page was not running"
    fi
}
