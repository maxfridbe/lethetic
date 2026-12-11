import os, subprocess, sys, shutil
REPO = sys.argv[1]; HIDDEN = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'hidden')
def sh(cmd, **k): return subprocess.run(cmd, shell=True, cwd=REPO, capture_output=True, text=True, timeout=300, **k)
def hide_in():
    if os.path.isdir(HIDDEN): shutil.copytree(HIDDEN, REPO, dirs_exist_ok=True)
hide_in()
r = sh("podman run --rm -v \"$PWD\":/w:Z -w /w localhost/lethetic-build cargo test 2>&1")
sys.exit(0 if r.returncode == 0 and "test result: ok" in r.stdout else 1)

