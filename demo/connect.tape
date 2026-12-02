# Whole take plays at 1:1 (make-gif-flat.sh, no ramp) — this tape's claim is
# that a module can be attached to a pod that is already running, so the
# before and the after both have to be watchable.
#
# Dwell rule, applied to every visible beat below: a hold is 1.5s plus 0.1s per
# line the beat printed, clamped to [2s, 6s]; the one payoff beat (beat 7,
# `netcheck.sh` running inside the pod) gets +1.5s on top; a beat whose output
# is a single line holds 2s; a typed line that prints nothing holds 1s. A
# reader needs time in proportion to what landed on screen, so each Sleep below
# carries the line count it was computed from, measured off a real render of
# that verb rather than guessed. The closing hold reads nothing and stays 2s.
Output "demo/.out/connect/"

# Records on the HOST against the same throwaway kind cluster k8s.tape uses
# (`demo/scripts/setup-k8s-demo.sh up`), for the same reason: the beats are
# kubectl against a live cluster.
Require kubectl

Set Shell "bash"
# Same font as every other per-surface tape. No Nerd Font glyphs are on screen
# here, but cfgd's own output (icons, rules) shares the terminal.
Set FontFamily "FiraCode Nerd Font Mono"
Set FontSize 15
Set Width 1320
# Sized to the tallest scene: the closing hold stacks every beat with a few
# rows of headroom, and beat 1's `==>` header has to still be on screen when
# the loop rests — at 1000 it had scrolled off.
Set Height 1140
Set TypingSpeed 50ms
Set Padding 20
Set Framerate 50

# Hidden setup: the demo cluster's own kubeconfig and the freshly built
# binaries, then the starting point this tape opens on — the nettools artifact
# in the registry, its Module, and a pod that asked for it and is already
# running. Publishing a module is k8s.tape's claim, not this one's, so it
# happens off camera here.
Hide
# CFGD_THEME is pinned because this tape records on the HOST, where cfgd (and
# `kubectl cfgd`, which resolves the same config) reads the recording
# operator's own ~/.config/cfgd — dracula is the preset the rest of the set
# lands on (`cfgd init --theme dracula`, hidden in four tapes and on camera in
# init.tape; the sync fixture writes `spec.output.theme` straight into its cfgd.yaml),
# so the whole set renders in one theme whatever the operator's config names.
# CFGD_NO_UPDATE_CHECK does on the host what the demo image's ENV does for the
# container tapes: the check queries the GitHub API unauthenticated, so a
# rate-limited recording host prints a warning on camera.
Type "export KUBECONFIG=$HOME/.cache/cfgd-debug/demo-k8s/kubeconfig PATH=$HOME/.cache/cfgd-debug/demo-k8s/bin:$PATH CFGD_THEME=dracula CFGD_NO_UPDATE_CHECK=1"
Enter
Sleep 500ms
Type "cd $HOME/.cache/cfgd-debug/demo-k8s/fixture"
Enter
Sleep 500ms
# The prompt the other tapes get from the demo container's own `tj` account on
# a `--hostname jarvispro` container. Set explicitly here because this shell is
# the recording host's, and every `Wait` below keys off the `demo$` it ends in.
Type "export PS1='tj@jarvispro:~/demo$ '"
Enter
Wait@30s /demo\$$/
Type "cfgd module push ./nettools --artifact localhost:5001/demo/nettools:v1"
Enter
Wait@2m /demo\$$/
Type "kubectl apply -f debug-module.yaml && kubectl apply -f app-pod.yaml"
Enter
Wait@2m /demo\$$/
Type "kubectl wait --for=condition=Ready pod/app --timeout=180s"
Enter
Wait@5m /demo\$$/
Type "clear"
Enter
Sleep 500ms
Show
Sleep 1s

# Beat 1: what the module IS — one script under bin/. Both files fit on screen
# at head's default 10 lines, and the `==>` headers name each one, so the
# artifact the Module below points at, the directory that lands in the debug
# shell and the command that finally runs there are visibly the same file.
Type "head nettools/module.yaml nettools/bin/netcheck.sh"
Enter
Wait@30s /demo\$$/
# 15 lines → 3.0s
Sleep 3s

# Beat 2: the policy that makes the rest of this tape possible. The Module points
# at the pushed artifact, and `mountPolicy: Debug` stages the module's CSI
# volume on any pod that asks for it and mounts it into none of that pod's own
# containers — the module is on the node, ready, and invisible to the
# application.
Type "cat debug-module.yaml"
Enter
Wait@30s /demo\$$/
# 7 lines → 2.2s
Sleep 2200ms

# Beat 3: the "not in the container" half, proven rather than asserted. The pod
# carries the annotation and is running, and its own container has no
# /cfgd-modules at all — the error IS the evidence. `-c app` names the
# container so kubectl's "Defaulted container" preamble never appears.
Type "kubectl exec app -c app -- ls /cfgd-modules"
Enter
Wait@60s /demo\$$/
# 2 lines → 2s
Sleep 2s

# Beat 4: attach it. One command adds an ephemeral container to the pod that is
# already running, mounts the staged module into it, and puts the module's bin
# directory on that container's PATH.
Type "kubectl cfgd debug app --module nettools:v1 --image busybox:1.36"
Enter
Wait@60s /demo\$$/
# 7 lines → 2.2s
Sleep 2200ms

# Beat 5: the shell, taken with the command the previous beat printed. The
# prompt is the one cfgd set on the ephemeral container, so it names the module
# that is mounted in the shell being typed into. kubectl's "try pressing enter"
# hint is not acted on: attaching makes busybox's ash redraw its prompt on its
# own (recorded with and without the keystroke, the empty prompt lines are
# identical), so a keystroke here would only add one more.
Type "kubectl attach -n demo app -c cfgd-debug -it"
Enter
Wait+Screen@60s /\[cfgd:nettools:v1\]/
# 5 lines → 2s
Sleep 2s

# Beat 6: the same directory the app container lacked, mounted here — the
# module's bin/ is the file beat 1 showed.
Type "ls /cfgd-modules/nettools/bin"
Enter
Wait+Screen@30s /netcheck\.sh/
# 1 line → 2s
Sleep 2s

# Beat 7: the payoff. `netcheck.sh` is the module's own file, reached by name
# off the PATH cfgd set, and it reports the address and resolver of the pod it
# is running beside — so it is genuinely inside that pod's network namespace
# and not somewhere else.
Type "netcheck.sh"
Enter
Wait+Screen@30s /resolver/
# 3 lines → 2s, +1.5s as this tape's payoff beat
Sleep 3500ms

# Leaving the shell ends the ephemeral container with it.
Type "exit"
Enter
Wait@60s /demo\$$/
# 2 lines → 2s
Sleep 2s

# Beat 8: the boundary held. The application's own container never gained the
# module — the mount was scoped to the debug shell, which has now gone.
Type "kubectl exec app -c app -- ls /cfgd-modules"
Enter
Wait@60s /demo\$$/
# 2 lines → 2s
Sleep 2s

# Closing hold — the last beat's own hold already covers reading it; this is
# only the breath before the loop snaps back.
Sleep 2s
