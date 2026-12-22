#!/usr/bin/env bash
# Verify the original policy or one challenge.py overlay. Network disabled.
set -euo pipefail
umask 077
ulimit -c 0
: "${RATTLE_ROOT:?path to the pinned upstream rattle directory containing MODULE.bazel}"
: "${RATTLE_BUILD:=$RATTLE_ROOT/build}"
: "${ANTT_BIN:=$RATTLE_BUILD/cargo/release/antt}"
root=$(realpath -e -- "$RATTLE_ROOT")
policy=$(dirname "$(realpath -e -- "$0")")
spec=$policy/specs/Lib.antt
mode=positive
overlay=()
if [[ $# == 2 && -f $2 && ! -L $2 && $2 == /* ]]; then
    case $1 in
        src/lib.rt) mode=rattle; overlay=(--ro-bind "$2" /policy/src/lib.rt) ;;
        specs/Lib.antt) mode=antt; spec=$2 ;;
        *) exit 2 ;;
    esac
    sha256sum -- "$2"
elif [[ $# != 0 ]]; then
    echo "Use no arguments for positive checks, or invoke through challenge.py." >&2
    exit 2
fi
# Only the compiler inputs and a disposable Bazel cache enter the namespace.
box=(bwrap --new-session --die-with-parent --unshare-all --unshare-user --disable-userns
     --clearenv --cap-drop ALL --ro-bind /usr /usr --tmpfs /usr/local
     --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64
     --proc /proc --dev /dev --size 2147483648 --tmpfs /tmp
     --size 2147483648 --tmpfs /work --dir /work/home --setenv HOME /work/home
     --setenv TMPDIR /tmp --setenv PATH /usr/bin --setenv LANG C.UTF-8
     --setenv USER sandbox --setenv TZ UTC)
require_evidence() {
    # Keep the verifier's real exit status in negative runs, including tool errors.
    if [[ $mode == positive ]]; then
        awk -v expected="$1" '{ print; if (index($0,expected)) seen=1 } END { if (!seen) exit 2 }'
    else
        cat
    fi
}
if [[ $mode != rattle ]]; then
    sha256sum -- "$ANTT_BIN" "$spec"
    "${box[@]}" --ro-bind "$ANTT_BIN" /antt --ro-bind "$root/../antt" /upstream \
        --dir /work/project/src --ro-bind "$spec" /work/project/src/Lib.antt \
        --chdir /work/project -- /usr/bin/bash -ec '
        echo "{\"name\":\"ledger\",\"mounts\":{\"std\":\"/upstream/lib\",\"native\":\"/upstream/lib/native\"},\"native-extensions\":[\"nat\"]}" > antt-project.json
        exec /antt check --no-cache src' 2>&1 | \
        require_evidence 'src/Lib.antt: 30 declaration(s) admitted, 0 rejected, 0 with holes'
    if [[ $mode == antt ]]; then exit 0; fi
fi
: "${BAZEL_BIN:?path to the Bazel 9.3.1 executable}"
: "${BAZEL_STATE:?private disposable directory outside the checkouts}"
: "${BAZEL_REGISTRY:?offline module registry}"
: "${BAZEL_DISTDIR:?offline archive directory}"
: "${BAZEL_CRATES:=$BAZEL_DISTDIR}"
state=$(realpath -e -- "$BAZEL_STATE")
if [[ ! -d $state || ! -O $state || $(stat -c %a -- "$state") != 700 ||
      $state == "$policy"* || $state == "$root"* || $state == "$HOME" ]]; then
    echo "Use a dedicated, private Bazel output directory." >&2
    exit 2
fi
sha256sum -- "$BAZEL_BIN" "$RATTLE_BUILD/rattle" "$ANTT_BIN"
# Use the matching bootstrap AnTT for the upstream compiler rules.
bazel_check() {
    "${box[@]}" --ro-bind "$root/../antt" /src/antt --ro-bind "$root" /src/rattle \
        --ro-bind "$root/../x86-model" /src/x86-model --tmpfs /src/rattle/build \
        --ro-bind "$RATTLE_BUILD/rattle" /src/rattle/build/rattle \
        --ro-bind "$BAZEL_REGISTRY" /registry --ro-bind "$BAZEL_DISTDIR" /distdir \
        --ro-bind "$BAZEL_CRATES" /crates --ro-bind "$BAZEL_BIN" /bazel --bind "$state" /state \
        --ro-bind "$ANTT_BIN" /bootstrap_antt/bootstrap-antt \
        --ro-bind-data 3 /bootstrap_antt/BUILD.bazel --ro-bind-data 4 /bootstrap_antt/REPO.bazel \
        --ro-bind "$policy" /policy "${overlay[@]}" --chdir /policy -- \
        /bazel --ignore_all_rc_files --batch --output_user_root=/state \
        --host_jvm_args=-XX:ActiveProcessorCount=4 --host_jvm_args=-Xmx1900m "$1" \
        --override_module=rattle=/src/rattle \
        --override_repository=rattle++antt_src+antt_src=/bootstrap_antt \
        --registry=file:///registry --distdir=/distdir --distdir=/crates --lockfile_mode=off \
        --define checked=off --symlink_prefix=/work/bazel- --incompatible_strict_action_env \
        --jobs=4 --local_resources=memory=11500 --local_resources=cpu=4 \
        --spawn_strategy=local --noshow_progress --verbose_failures "${@:2}" 4</dev/null 3<<'BUILD'
genrule(
    name = "antt",
    srcs = ["bootstrap-antt"],
    outs = ["antt-bin"],
    executable = True,
    cmd = "cp $< $@ && chmod +x $@",
    visibility = ["//visibility:public"],
)
BUILD
}
if [[ $mode == rattle ]]; then
    bazel_check build //:hk_reservation
else
    bazel_check build //:hk_reservation //shadow:policy_shadow
    bazel_check test --test_output=all --cache_test_results=no //:boundary_test 2>&1 | \
        require_evidence '14 passed, 0 failed'
    programs=("$state"/*/execroot/_main/bazel-out/*/bin/shadow/policy_shadow)
    [[ ${#programs[@]} == 1 ]]
    bin=${programs[0]}
    test -s "$bin.theorem"
    test -s "$(dirname "$bin")/../hk_reservation.theorem"
    test ! -e "$bin.verdict.axioms"
    cmp "$bin" "$bin.verdict"
    sha256sum -- "$bin" "$bin.verdict" "$bin.theorem" "$(dirname "$bin")/../hk_reservation.theorem"
fi
