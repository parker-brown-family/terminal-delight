# shellcheck shell=bash
# A display nobody can see, for the scripts that open a real window and need
# nothing from the compositor: workbench-smoke.sh, td-left-bar-usecases.sh,
# td-survival-test.sh, shift-select-manual.sh, program-mouse-check.sh and
# bench-doc-check.sh.
# hidden-window.sh starts one too, for the scripts that call hidden_private.
# Sourced, never run. A script that has to run under Hyprland itself uses
# lib/hidden-window.sh instead.
#
#   private_display
#       Start an Xvfb on a free display, and export the environment that puts a
#       window there: DISPLAY, no WAYLAND_DISPLAY and no Hyprland, so nothing
#       started after it can reach the desktop, and software Vulkan, because an
#       Xvfb has no graphics card behind it. Exits 2, having started nothing,
#       when this machine has no Xvfb or no software Vulkan driver.
#   private_homes <dir>
#       Give everything started after it settings, state, data, cache and a
#       runtime folder of its own under <dir>, and stand-ins for the programs
#       that would reach the desktop or read a person's own records: what opens
#       a link, what shows a notification, and the collector of agent usage,
#       which reads every transcript on the machine when its cache is new.
#   private_end [<dir>]
#       Stop every program started with those homes, whoever its parent is now,
#       then the display. With <dir>, remove the homes too, once nothing is left
#       to write in them.
#   private_pid <name>
#       The pid of the program called <name> that this run started. Another one
#       like it, a person's own among them, is never the answer.
#   private_window <pid>
#       Wait for that program's window and give it a size. The display has no
#       window manager, and a window nobody has sized is never drawn.
#   private_shot <file.png>
#       Photograph the whole display. Fails when ImageMagick is missing, or when
#       the picture is still one flat colour after 30 s, which is a window that
#       has drawn nothing. A debug build in software takes several.
#
# TD_VK_ICD names the software driver's JSON file when it is not in
# /usr/share/vulkan/icd.d (Arch: the vulkan-swrast package; Ubuntu:
# mesa-vulkan-drivers).

PRIVATE_XVFB=""
PRIVATE_RUNTIME=""

private_display() {
  local icd=${TD_VK_ICD:-} number
  command -v Xvfb >/dev/null || { echo "needs Xvfb, so that no window opens on the desktop" >&2; exit 2; }
  if [ -z "$icd" ]; then
    for icd in /usr/share/vulkan/icd.d/lvp_icd*.json; do break; done
  fi
  [ -r "$icd" ] || { echo "needs a software Vulkan driver (vulkan-swrast), or TD_VK_ICD set to one's JSON file" >&2; exit 2; }
  # Xvfb picks the number and says which, once it is ready to be drawn on.
  exec {PRIVATE_FD}< <(exec Xvfb -displayfd 1 -screen 0 1400x900x24 -nolisten tcp 2>/dev/null)
  PRIVATE_XVFB=$!
  if ! read -r -t 20 -u "$PRIVATE_FD" number || [ -z "$number" ]; then
    kill "$PRIVATE_XVFB" 2>/dev/null
    echo "Xvfb did not start" >&2
    exit 2
  fi
  unset WAYLAND_DISPLAY HYPRLAND_INSTANCE_SIGNATURE
  export DISPLAY=":$number" XDG_SESSION_TYPE=x11
  export VK_ICD_FILENAMES="$icd" VK_DRIVER_FILES="$icd" LIBGL_ALWAYS_SOFTWARE=1
}

private_homes() {
  local dir=$1 name
  mkdir -p "$dir"/{config,state,data,cache,rt,bin}
  chmod 700 "$dir/rt"
  for name in xdg-open uwsm-app notify-send omarchy-agent-usage-update; do
    printf '#!/bin/sh\nexit 0\n' > "$dir/bin/$name"
    chmod +x "$dir/bin/$name"
  done
  PRIVATE_RUNTIME="$dir/rt"
  export XDG_CONFIG_HOME="$dir/config" XDG_STATE_HOME="$dir/state" XDG_DATA_HOME="$dir/data"
  export XDG_CACHE_HOME="$dir/cache" XDG_RUNTIME_DIR="$dir/rt" PATH="$dir/bin:$PATH"
}

# The pids of everything started with this run's runtime folder, and of all
# their children: a program with a privilege of its own, as btop often has, does
# not show its environment. A process carries the environment it was started
# with, so this shell, which had another, is not among them.
private_pids() {
  local mine
  [ -n "$PRIVATE_RUNTIME" ] || return 0
  # Without the variable itself, or grep would find itself.
  mine=$(env -u XDG_RUNTIME_DIR grep -lzFx "XDG_RUNTIME_DIR=$PRIVATE_RUNTIME" /proc/[0-9]*/environ 2>/dev/null |
    tr -dc '0-9\n')
  [ -n "$mine" ] || return 0
  env -u XDG_RUNTIME_DIR ps -eo pid=,ppid= | awk -v mine="$mine" '
    BEGIN { n = split(mine, m, "\n"); for (i = 1; i <= n; i++) own[m[i]] = 1 }
    { parent[$1] = $2 }
    END {
      for (p in parent) {
        for (at = p; at > 1 && !(at in own); at = parent[at]) {}
        if (at in own) print p
      }
    }'
}

private_pid() {
  local p
  for p in $(private_pids); do
    [ "$(cat "/proc/$p/comm" 2>/dev/null)" = "$1" ] && { echo "$p"; return 0; }
  done
  return 1
}

private_end() {
  local p how
  for how in TERM TERM KILL; do
    for p in $(private_pids); do kill "-$how" "$p" 2>/dev/null; done
    for _ in 1 2 3 4 5 6 7 8 9 10; do [ -z "$(private_pids)" ] && break 2; sleep 0.1; done
  done
  [ -n "$PRIVATE_XVFB" ] && kill "$PRIVATE_XVFB" 2>/dev/null
  PRIVATE_XVFB=""
  [ -n "${1:-}" ] && rm -rf "$1"
  return 0
}

private_window() {
  local id=""
  command -v xdotool >/dev/null || { echo "needs xdotool, to size the window on its display" >&2; return 1; }
  for _ in $(seq 1 100); do
    id=$(xdotool search --onlyvisible --pid "$1" 2>/dev/null | tail -1)
    [ -n "$id" ] && break
    kill -0 "$1" 2>/dev/null || return 1
    sleep 0.2
  done
  [ -n "$id" ] || return 1
  xdotool windowmove "$id" 0 0 windowsize "$id" 1399 899
  sleep 0.5
  xdotool windowsize "$id" 1400 900 windowfocus "$id"
}

private_shot() {
  for _ in $(seq 1 60); do
    import -window root "$1" 2>/dev/null || return 1
    [ "$(identify -format %k "$1" 2>/dev/null)" = 1 ] || return 0
    sleep 0.5
  done
  return 1
}
