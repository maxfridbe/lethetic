import os, subprocess, sys, shutil
REPO = sys.argv[1]; HIDDEN = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'hidden')
def sh(cmd, **k): return subprocess.run(cmd, shell=True, cwd=REPO, capture_output=True, text=True, timeout=300, **k)
def hide_in():
    if os.path.isdir(HIDDEN): shutil.copytree(HIDDEN, REPO, dirs_exist_ok=True)
hide_in()
ok = True
ok &= sh("python3 -c \"from textutil import slugify, word_count; assert slugify('Hello,  World!')=='hello-world'; assert slugify('--A_b--')=='a-b'; assert word_count(' a b  c ')==3\"").returncode == 0
ok &= sh("python3 cli.py slug 'Hello, World!'").stdout.strip() == "hello-world"
ok &= sh("python3 cli.py count 'a b c'").stdout.strip() == "3"
ok &= "usage" in open(os.path.join(REPO, "README.md")).read().lower() and "slug" in open(os.path.join(REPO, "README.md")).read()
sys.exit(0 if ok else 1)

