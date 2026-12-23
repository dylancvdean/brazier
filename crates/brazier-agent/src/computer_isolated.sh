# The first process of an isolated desktop. See computer_isolated.rs.
# Each line on standard input is a command to run in the desktop. When the
# input ends this script does too, and the kernel ends everything it started.
dir=${BRAZIER_DESKTOP_DIR:?}
unset BRAZIER_DESKTOP_DIR
cd "$HOME" || exit 1
exec 2>"$dir/session.log" >&2

dbus-daemon --session --nofork --nopidfile --address="$DBUS_SESSION_BUS_ADDRESS" </dev/null &
pipewire </dev/null &
kwin_wayland --virtual --width "$1" --height "$2" --socket wayland-0 \
    --no-lockscreen --no-global-shortcuts </dev/null &
while [ ! -S "$XDG_RUNTIME_DIR/pipewire-0" ] || [ ! -S "$XDG_RUNTIME_DIR/bus" ]; do sleep 0.05; done
wireplumber </dev/null &

number=0
while IFS= read -r command; do
    number=$((number + 1))
    (
        sh -c "$command" </dev/null >"$dir/app-$number.log" 2>&1
        echo $? >"$dir/app-$number.status"
    ) &
done

# End everything else first, or KWin writes to the folder while it is deleted.
# This reaches every process it can see, so only do it inside the namespace.
if [ $$ = 1 ]; then
    kill -9 -1
    wait
fi
for _ in 1 2 3 4 5; do
    rm -rf "$dir" && break
    sleep 0.1
done
