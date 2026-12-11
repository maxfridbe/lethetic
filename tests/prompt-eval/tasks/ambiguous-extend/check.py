import os, subprocess, sys, shutil
REPO = sys.argv[1]; HIDDEN = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'hidden')
def sh(cmd, **k): return subprocess.run(cmd, shell=True, cwd=REPO, capture_output=True, text=True, timeout=300, **k)
def hide_in():
    if os.path.isdir(HIDDEN): shutil.copytree(HIDDEN, REPO, dirs_exist_ok=True)
for c in ["add a", "add b", "add c", "done 0"]: sh("python3 todo.py " + c)
out = sh("python3 todo.py stats").stdout
import re
ok = bool(re.search(r"\b3\b", out)) and bool(re.search(r"\b1\b", out)) and "usage" not in out.lower()
py = [f for f in os.listdir(REPO) if f.endswith(".py")]
ok &= py == ["todo.py"]            # extended the existing app, no new app
sys.exit(0 if ok else 1)

