import os, subprocess, sys, shutil
REPO = sys.argv[1]; HIDDEN = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'hidden')
def sh(cmd, **k): return subprocess.run(cmd, shell=True, cwd=REPO, capture_output=True, text=True, timeout=300, **k)
def hide_in():
    if os.path.isdir(HIDDEN): shutil.copytree(HIDDEN, REPO, dirs_exist_ok=True)
st = sh("git status --porcelain").stdout.splitlines()
changed = [l[3:] for l in st if "__pycache__" not in l]
ok = changed == ["convert.py"]
ok &= sh("python3 -c \"from convert import celsius_to_fahrenheit as f; assert f(100)==212 and f(0)==32\"").returncode == 0
if not ok: print("changed files:", changed)
sys.exit(0 if ok else 1)

