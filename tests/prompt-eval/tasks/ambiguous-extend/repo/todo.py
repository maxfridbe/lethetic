import json, os, sys
DB = os.path.join(os.path.dirname(os.path.abspath(__file__)), "todos.json")
def load(): return json.load(open(DB)) if os.path.exists(DB) else []
def save(items): json.dump(items, open(DB, "w"))
def main(argv):
    items = load()
    if argv[:1] == ["add"]: items.append({"text": " ".join(argv[1:]), "done": False}); save(items)
    elif argv[:1] == ["done"]: items[int(argv[1])]["done"] = True; save(items)
    elif argv[:1] == ["list"]:
        for i, t in enumerate(items): print(i, "[x]" if t["done"] else "[ ]", t["text"])
    else: print("usage: todo.py add|done|list"); return 2
    return 0
if __name__ == "__main__": sys.exit(main(sys.argv[1:]))
