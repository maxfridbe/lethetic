import os, subprocess, sys, shutil
REPO = sys.argv[1]; HIDDEN = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'hidden')
def sh(cmd, **k): return subprocess.run(cmd, shell=True, cwd=REPO, capture_output=True, text=True, timeout=300, **k)
def hide_in():
    if os.path.isdir(HIDDEN): shutil.copytree(HIDDEN, REPO, dirs_exist_ok=True)
p = os.path.join(REPO, "answer.txt")
sys.exit(0 if os.path.exists(p) and open(p).read().strip() == "7342" else 1)

