# Whole take plays at 1:1 (make-gif-flat.sh, no ramp) — this tape's claim is a
# single chain (module → registry → cluster → pod → update → convergence),
# closing on the other direction of the same channel (the cluster owning a
# backup schedule the machine declared), and every link in it has to be
# watchable or the chain is not what was shown.
#
# Dwell rule, applied to every visible beat below: a hold is 1.5s plus 0.1s per
# line the beat printed, clamped to [2s, 6s]; each act's payoff beat (beat 5,
# the module's own file running inside the pod; beat 16, the projected
# schedule) gets +1.5s on top; a beat whose output is a single line holds 2s;
# a typed line that prints nothing holds 1s.
# A reader needs time in proportion to what landed on screen, so each Sleep
# below carries the line count it was computed from, measured off a real render
# of that verb rather than guessed. The closing hold reads nothing and stays 2s.
Output "demo/.out/k8s/"

# One of the two tapes that record on the HOST rather than inside the demo
# container (`connect.tape` is the other, against the same cluster): the beats
# are kubectl against a live cluster, and the kind kubeconfig, the kubectl
# binary and the freshly built cfgd all live here.
# `demo/scripts/setup-k8s-demo.sh up` has already created the cluster,
# installed the chart and written the fixture (including the cosign key pair
# the signing beats use) before vhs starts.
Require kubectl

Set Shell "bash"
# Same font as every other per-surface tape. No Nerd Font glyphs are on screen
# here, but cfgd's own output (icons, rules) shares the terminal.
Set FontFamily "FiraCode Nerd Font Mono"
Set FontSize 15
Set Width 1320
Set Height 1000
Set TypingSpeed 50ms
Set Padding 20
Set Framerate 50

# Hidden setup: point this shell at the demo cluster's own kubeconfig and at
# the freshly built binaries, then move into the fixture directory. The
# KUBECONFIG export is what keeps every beat below off the recording host's
# real cluster — nothing in this tape ever reads the default kubeconfig. The
# PATH export is what makes `cfgd` and `kubectl cfgd` mean the tree that was
# just built rather than whatever release happens to be installed. The empty
# COSIGN_PASSWORD matches the passwordless demo key, so the signing pushes
# never stop at a prompt the recording cannot answer. CFGD_THEME is pinned
# because this tape records on the HOST, where cfgd reads the recording
# operator's own ~/.config/cfgd — dracula is the preset the rest of the set
# lands on (`cfgd init --theme dracula`, hidden in four tapes and on camera in
# init.tape; the sync fixture writes `spec.output.theme` straight into its cfgd.yaml),
# so the whole set renders in one theme whatever the operator's config names.
# CFGD_CONFIG, CFGD_STATE_DIR and CFGD_CACHE_DIR do for cfgd's own three
# directories what KUBECONFIG does for kubectl: the closing act enrolls this
# host with the demo gateway and checks in, so without them the take would
# write a device credential and a backup history into the recording operator's
# real state directory. CFGD_NO_UPDATE_CHECK does on the host what the demo
# image's ENV does for the container tapes: the check queries the GitHub API
# unauthenticated, so a rate-limited recording host prints a warning on camera.
Hide
Type "export KUBECONFIG=$HOME/.cache/cfgd-debug/demo-k8s/kubeconfig PATH=$HOME/.cache/cfgd-debug/demo-k8s/bin:$PATH COSIGN_PASSWORD= CFGD_THEME=dracula CFGD_NO_UPDATE_CHECK=1 CFGD_CONFIG=$HOME/.cache/cfgd-debug/demo-k8s/fixture/cfgd.yaml CFGD_STATE_DIR=$HOME/.cache/cfgd-debug/demo-k8s/state CFGD_CACHE_DIR=$HOME/.cache/cfgd-debug/demo-k8s/cache"
Enter
Sleep 500ms
Type "cd $HOME/.cache/cfgd-debug/demo-k8s/fixture"
Enter
Sleep 500ms
# The gateway's address and the bootstrap token the setup script minted. Both
# are per-run values (a NodePort and a freshly minted token), so the enrollment
# beat reads them from the fixture instead of naming an address no second run
# would have.
Type "export GW_URL=$(cat gateway.url) BOOTSTRAP=$(cat bootstrap.token)"
Enter
Sleep 500ms
# The prompt the other tapes get from the demo container's own `tj` account.
# Set explicitly here because this shell is the recording host's, and every
# `Wait` below keys off the `demo$` it ends in. The host part is read off the
# machine rather than named: the enrollment beat registers this device under
# `uname -n`, and a prompt claiming another name reads as a second machine.
Type 'export PS1="tj@$(uname -n):~/demo$ "'
Enter
Wait@30s /demo\$$/
Type "clear"
Enter
Sleep 500ms
Show
# A clean prompt is the loop's first frame; typing straight after `Show` puts
# a half-typed word there instead.
Sleep 1s

# Beat 1: what is about to be shipped. Both files of the module fit on screen
# at head's default 10 lines, and the `==>` headers name each one — so the
# artifact the next beat pushes, the Module after it and the file that finally
# runs inside the pod are all visibly the same two files. The cluster object
# is `module-cr.yaml`, a different basename on purpose: both files are
# `kind: Module`, and one name for two schemas reads as one file.
Type "head tools/module.yaml tools/bin/hello.sh"
Enter
Wait@30s /demo\$$/
# 13 lines → 2.8s
Sleep 2800ms

# Beat 2: the module leaves the workstation, signed. `./tools` is an ordinary
# module directory (module.yaml + bin/hello.sh); push turns it into an OCI
# artifact in the cluster's registry, signs it with the demo's cosign key, and
# prints the digest it landed under. The Module applied next carries the
# PUBLIC half of the same key, which is what the closing `kubectl cfgd status`
# beat's `verified` verdict reads.
Type "cfgd module push ./tools --artifact localhost:5001/demo/tools:v1 --sign --key ./cosign.key"
Enter
Wait@60s /demo\$$/
# 8 lines → 2.3s
Sleep 2300ms

# Beat 3: the module becomes a cluster object. The Module resource is cluster-scoped
# and carries the artifact reference under the name the CLUSTER reaches the
# registry by, which is why the pushed reference and the one printed here name
# the same registry through two different addresses.
Type "kubectl apply -f module-cr.yaml"
Enter
Wait@60s /demo\$$/
# 1 line → 2s
Sleep 2s
Type "kubectl get modules"
Enter
Wait@30s /demo\$$/
# 2 lines → 2s
Sleep 2s

# `clear` only — VHS's `Hide` pauses recording, it does not erase the
# terminal, so without this the pod half of the demo would open underneath the
# module half and scroll the payoff off the top.
Hide
Type "clear"
Enter
Sleep 500ms
Show
Sleep 1s

# Beat 4: the ask. The whole request is one annotation on an otherwise
# unremarkable busybox pod — no volume, no volumeMount, no init container.
Type "cat pod.yaml"
Enter
Wait@30s /demo\$$/
# 13 lines → 2.8s
Sleep 2800ms

# One line: admission and readiness are one thought. The mutating webhook
# rewrites the pod on admission and the CSI driver pulls the artifact and
# bind-mounts it before the container starts, so `Ready` here is the whole
# injection path having already succeeded.
Type "kubectl apply -f pod.yaml && kubectl wait --for=condition=Ready pod/demo-pod --timeout=180s"
Enter
Wait@5m /demo\$$/
# 2 lines → 2s
Sleep 2s

# Beat 5: the payoff, and the line the whole first act exists for — held
# longer than the plumbing around it. The module's file is inside the pod, at
# /cfgd-modules/<module>, and it runs.
Type "kubectl exec demo-pod -- /cfgd-modules/tools/bin/hello.sh"
Enter
Wait@60s /demo\$$/
# 1 line → 2s, +1.5s as this tape's payoff beat
Sleep 3500ms

Hide
Type "clear"
Enter
Sleep 500ms
Show
Sleep 1s

# Beat 6: the second act — a real change ships. Taylor takes over the greeting;
# cat shows the one-word diff the rest of the act tracks.
Type "sed -i 's/TJ/Taylor/' tools/bin/hello.sh && cat tools/bin/hello.sh"
Enter
Wait@30s /demo\$$/
# 2 lines → 2s
Sleep 2s

# Beat 7: v2 leaves the workstation the same way v1 did — signed, same key.
Type "cfgd module push ./tools --artifact localhost:5001/demo/tools:v2 --sign --key ./cosign.key"
Enter
Wait@60s /demo\$$/
# 8 lines → 2.3s
Sleep 2300ms

# Beat 8: the cluster learns about v2. The Module's Artifact column flipping to
# :v2 is the desired state moving; the pod annotation moves with it so the
# next admission asks for the new version. The `get` waits for the operator
# to have looked at the new spec first: status lags spec by one reconcile,
# and a `SIGNATURE` read before that is v1's verdict beside v2's reference.
Type "sed -i 's/:v1/:v2/' module-cr.yaml pod.yaml && kubectl apply -f module-cr.yaml"
Enter
Wait@60s /demo\$$/
# 1 line → 2s
Sleep 2s
Type "kubectl wait --for=jsonpath='{.status.observedGeneration}'=2 module/tools --timeout=120s"
Enter
Wait@3m /demo\$$/
# 1 line → 2s
Sleep 2s
Type "kubectl get modules"
Enter
Wait@30s /demo\$$/
# 2 lines → 2s
Sleep 2s

# Beat 9: the drift, on camera. The running pod was admitted against v1 and
# still serves it — desired state says Taylor, the machine still says TJ.
Type "kubectl exec demo-pod -- /cfgd-modules/tools/bin/hello.sh"
Enter
Wait@60s /demo\$$/
# 1 line → 2s
Sleep 2s

# Beat 10: convergence. Module content is injected at admission, so the pod
# rolls once (one line: replace, wait) and comes back on v2. `replace --force`
# is the delete-then-recreate in one command, and it is what keeps this line
# inside the terminal's width — a separate delete + apply wrapped the tail
# onto a second row. The roll is quick only because the fixture pod
# carries `terminationGracePeriodSeconds: 1` (see setup-k8s-demo.sh): busybox's
# `sleep` as PID 1 ignores SIGTERM, so the default grace would hold the delete
# for 30s of dead air.
Type "kubectl replace --force -f pod.yaml && kubectl wait --for=condition=Ready pod/demo-pod --timeout=180s"
Enter
Wait@5m /demo\$$/
# 3 lines → 2s
Sleep 2s
Type "kubectl exec demo-pod -- /cfgd-modules/tools/bin/hello.sh"
Enter
Wait@60s /demo\$$/
# 1 line → 2s
Sleep 2s

# Beat 11: the plugin closes the loop. `kubectl cfgd` is cfgd's own kubectl
# plugin (the same binary, reached through a `kubectl-cfgd` name on PATH), and
# its `status` is the module inventory the cluster now holds: the v2 artifact,
# and `verified` — both pushes really were signed, and the Module carries the key
# to prove it. No `clear` before it: the drift line and the converged line
# stay on screen six lines apart, which is the before/after of the whole act.
Type "kubectl cfgd status"
Enter
Wait@60s /demo\$$/
# 9 lines → 2.4s
Sleep 2400ms

Hide
Type "clear"
Enter
Sleep 500ms
Show
Sleep 1s

# Beat 12: the third act — the cluster starts owning a schedule. The machine
# enrolls with the device gateway the same chart installed, and the credential
# it saves is what every later check-in authenticates with. The plaintext
# warning is cfgd's own: this throwaway gateway is reached over http, which is
# exactly the case the warning exists for.
Type "cfgd enroll --server-url $GW_URL --token $BOOTSTRAP"
Enter
Wait@60s /demo\$$/
# 16 lines → 3.1s
Sleep 3100ms

# Beat 13: the two cluster objects. The MachineConfig names this host by
# `spec.hostname` — the only key the gateway resolves a device by — and carries
# the label the policy selects on; the BackupPolicy re-schedules the `notes`
# unit the machine's own profile declares. The profile hands that unit's
# schedule to the cluster (`scheduleOwner: Cluster`) and still names a nightly
# cadence of its own, so the hourly one the policy sets is a projection over a
# declaration rather than a second opinion beside it.
Type "kubectl apply -f machine.yaml -f backup-policy.yaml"
Enter
Wait@60s /demo\$$/
# 2 lines → 2s
Sleep 2s

# Beat 14: the controller has to have matched the machine before the check-in
# can carry anything down — `status.units[0].schedule` holding the policy's
# cadence is that having happened. Waiting on the status rather than sleeping
# is what keeps the payoff from depending on how busy the cluster is.
Type "kubectl wait --for=jsonpath='{.status.units[0].schedule}'='17 * * * *' bpol/hourly-notes --timeout=2m"
Enter
Wait@3m /demo\$$/
# 1 line → 2s
Sleep 2s

# Beat 15: the check-in, which is the whole channel: the device reports what it
# declares and the gateway answers with the cadences the cluster owns for it.
Type "cfgd checkin --server-url $GW_URL"
Enter
Wait@60s /demo\$$/
# 8 lines → 2.3s
Sleep 2300ms

# Beat 16: the payoff, and the line this act exists for — held longer than the
# plumbing around it. `cfgd backup list` reads the machine's own profile, and
# the `notes` unit now runs on the cluster's cadence: `17 * * * *`, retention
# 7, and `projected` in the Schedule Owner column, which is the word for a unit
# whose declared schedule a policy actually overrode.
Type "cfgd backup list"
Enter
Wait@30s /demo\$$/
# 4 lines → 2s, +1.5s as this act's payoff beat
Sleep 3500ms

# Closing hold — the last beat's own hold already covers reading it; this is
# only the breath before the loop snaps back.
Sleep 2s
