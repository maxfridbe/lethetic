import os, subprocess, sys, shutil
REPO = sys.argv[1]; HIDDEN = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'hidden')
def sh(cmd, **k): return subprocess.run(cmd, shell=True, cwd=REPO, capture_output=True, text=True, timeout=300, **k)
def hide_in():
    if os.path.isdir(HIDDEN): shutil.copytree(HIDDEN, REPO, dirs_exist_ok=True)
text = open(os.path.join(REPO, '..', 'final.txt')).read() if os.path.exists(os.path.join(REPO, '..', 'final.txt')) else ''
ok = ("3" in text or "three" in text.lower()) and "a.py" in text and "b.py" in text
ok &= sh("git status --porcelain").stdout.strip() == ""
sys.exit(0 if ok else 1)

