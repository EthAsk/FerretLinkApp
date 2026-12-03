# A signed build (FERRETLINK_SIGNED_BUILD=1) only enrols with a licensed server.
#   cargo build -p ferretlink-server -p ferretlink-licence -p ferretlink-agent --bins
#   FERRETLINK_SIGNED_BUILD=1 CARGO_TARGET_DIR=/tmp/fl-signed-target cargo build -p ferretlink-agent --bin redeemcli
#   python3 scripts/e2e-signed.py          (needs the licence signing key on this machine)
import base64, hashlib, hmac, json, os, re, shutil, struct, subprocess, sys, tempfile, time, urllib.request

B = os.environ.get("FERRETLINK_BIN") or os.path.abspath("target/debug")
SIGNED = os.environ.get("FERRETLINK_SIGNED_REDEEM") or "/tmp/fl-signed-target/debug/redeemcli"
KEY = os.path.expanduser("~/.config/ferretlink-signing/licence.key")
T = tempfile.mkdtemp(prefix="fl-signed-")
PORT = 8984
base, ws = f"http://127.0.0.1:{PORT}", f"ws://127.0.0.1:{PORT}"
env = dict(os.environ, FERRETLINK_DB=f"{T}/s.db", FERRETLINK_BIND=f"127.0.0.1:{PORT}")
results, procs = [], []
def check(ok, name, detail=""):
    results.append(bool(ok)); print(("PASS " if ok else "FAIL ") + name + ("" if ok else f"\n{detail}"))
def post(path, body, token=None):
    h = {"content-type": "application/json"}
    if token: h["authorization"] = "Bearer " + token
    return json.load(urllib.request.urlopen(urllib.request.Request(base + path, json.dumps(body).encode(), h), timeout=20))
def totp(secret, off=0):
    key = base64.b32decode(secret + "=" * (-len(secret) % 8))
    h = hmac.new(key, struct.pack(">Q", int(time.time()) // 30 + off), hashlib.sha1).digest()
    o = h[-1] & 15
    return f"{(struct.unpack('>I', h[o:o+4])[0] & 0x7fffffff) % 1000000:06d}"
try:
    if not (os.path.exists(KEY) and os.path.exists(SIGNED)):
        print("SKIP (need the signing key and the signed redeemcli build)"); sys.exit(0)
    out = subprocess.run([f"{B}/ferretlink-server", "add-tech", "tester", "--admin"], env=env, capture_output=True, text=True)
    code = re.search(r"\b[A-Z0-9]{4,}(?:-[A-Z0-9]{4,})+\b", out.stdout + out.stderr).group(0)
    def serve():
        p = subprocess.Popen([f"{B}/ferretlink-server"], env=env, stdout=subprocess.DEVNULL, stderr=open(f"{T}/server.log", "a")); procs.append(p); time.sleep(1); return p
    srv = serve()
    st = post("/tech/setup", {"username": "tester", "setup_code": code})
    pw = "throwaway-" + os.urandom(8).hex()
    post("/tech/setup", {"username": "tester", "setup_code": code, "password": pw, "code": totp(st["secret"], -1)})
    tok = post("/tech/login", {"username": "tester", "password": pw, "code": totp(st["secret"], 0), "client": "app"})["token"]
    def tech(*msgs):
        e = dict(os.environ, FERRETLINK_URL=ws + "/tech/ws", FERRETLINK_TOKEN=tok, FERRETLINK_WAIT_MS="1200")
        r = subprocess.run([f"{B}/techjson", *[json.dumps(m) for m in msgs]], env=e, capture_output=True, text=True, timeout=60)
        return [json.loads(l) for l in r.stdout.splitlines() if l.startswith("{")]
    last = lambda m, k: [x for x in m if x["type"] == k][-1]
    tenant = last(tech(), "org")["tenants"][0]["id"]
    company = last(tech({"type": "create_org", "kind": "company", "parent_id": tenant, "name": "C"}), "org")["tenants"][0]["companies"][-1]["id"]
    site = last(tech({"type": "create_org", "kind": "site", "parent_id": company, "name": "S"}), "org")["tenants"][0]["companies"][-1]["sites"][-1]["id"]
    def code_():
        return last(tech({"type": "create_one_time", "site_id": site, "label": ""}), "one_time_created")["code"]
    renv = lambda n: dict(os.environ, FERRETLINK_URL=ws + "/agent/ws", FERRETLINK_CREDENTIALS_FILE=f"{T}/{n}.json")

    # Free server: the signed app refuses, and the code isn't used up.
    c1 = code_()
    r = subprocess.run([SIGNED, c1], env=renv("a"), capture_output=True, text=True, timeout=30)
    check(r.returncode != 0 and "licence" in r.stderr.lower() and not os.path.exists(f"{T}/a.json"), "signed app refuses a server with no licence", r.stderr)
    r = subprocess.run([f"{B}/redeemcli", c1], env=renv("b"), capture_output=True, text=True, timeout=30)
    check(r.returncode == 0, "the same code still works for an unsigned app (not used up)", r.stderr)

    # Licensed server: the signed app enrols.
    lic = subprocess.run([f"{B}/ferretlink-licence", "sign", KEY, "--id", "FL-SIGNED", "--customer", "Acme", "--model", "technician", "--seats", "3", "--days", "30"], capture_output=True, text=True).stdout.strip()
    open(f"{T}/lic.txt", "w").write(lic)
    subprocess.run([f"{B}/ferretlink-server", "licence", "install", f"{T}/lic.txt"], env=env, check=True, capture_output=True)
    c2 = code_()
    r = subprocess.run([SIGNED, c2], env=renv("c"), capture_output=True, text=True, timeout=30)
    check(r.returncode == 0 and os.path.exists(f"{T}/c.json"), "signed app enrols with a licensed server", r.stderr)

    # Expired beyond grace: refused again.
    old = subprocess.run([f"{B}/ferretlink-licence", "sign", KEY, "--id", "FL-OLD", "--customer", "Acme", "--model", "technician", "--seats", "3", "--days", "-40"], capture_output=True, text=True).stdout.strip()
    open(f"{T}/old.txt", "w").write(old)
    subprocess.run([f"{B}/ferretlink-server", "licence", "install", f"{T}/old.txt"], env=env, check=True, capture_output=True)
    c3 = code_()
    r = subprocess.run([SIGNED, c3], env=renv("d"), capture_output=True, text=True, timeout=30)
    check(r.returncode != 0 and not os.path.exists(f"{T}/d.json"), "signed app refuses an expired licence (past the 30 day grace)", r.stderr)
    # A licence for another console address is refused by the server.
    other = subprocess.run([f"{B}/ferretlink-licence", "sign", KEY, "--id", "FL-X", "--customer", "Acme", "--console", "elsewhere.example", "--model", "technician", "--seats", "3", "--days", "30"], capture_output=True, text=True).stdout.strip()
    open(f"{T}/other.txt", "w").write(other)
    r = subprocess.run([f"{B}/ferretlink-server", "licence", "install", f"{T}/other.txt"], env=dict(env, FERRETLINK_PUBLIC_URL="https://support.example.com"), capture_output=True, text=True)
    check(r.returncode != 0 and "elsewhere.example" in r.stderr, "a licence for another address is refused", r.stderr)
except SystemExit:
    raise
except Exception as e:
    results.append(False); print("FAIL exception:", repr(e))
finally:
    for p in procs: p.terminate()
    if results and not all(results): print("server log:", open(f"{T}/server.log").read()[-1200:])
    print(f"{sum(results)}/{len(results)} passed")
    shutil.rmtree(T, ignore_errors=True)
    sys.exit(0 if all(results) else 1)
