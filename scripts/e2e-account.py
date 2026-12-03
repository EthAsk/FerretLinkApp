# End-to-end test of password change, licence install and branding on a
# throwaway server (localhost, temporary data). Needs the licence signing key
# at ~/.config/ferretlink-signing/licence.key for the licence part.
#   cargo build -p ferretlink-server -p ferretlink-licence -p ferretlink-agent --bins
#   python3 scripts/e2e-account.py
import base64, hashlib, hmac, json, os, re, shutil, struct, subprocess, sys, tempfile, time, urllib.request, urllib.error

B = os.environ.get("FERRETLINK_BIN") or os.path.abspath("target/debug")
T = tempfile.mkdtemp(prefix="fl-acct-")
PORT = 8978
base, ws = f"http://127.0.0.1:{PORT}", f"ws://127.0.0.1:{PORT}"
env = dict(os.environ, FERRETLINK_DB=f"{T}/server.db", FERRETLINK_BIND=f"127.0.0.1:{PORT}")
results, procs = [], []
KEY = os.path.expanduser("~/.config/ferretlink-signing/licence.key")

def check(ok, name, detail=""):
    results.append(bool(ok)); print(("PASS " if ok else "FAIL ") + name + ("" if ok else f"\n{detail}"))

def post(path, body, token=None, expect=200):
    h = {"content-type": "application/json"}
    if token: h["authorization"] = "Bearer " + token
    r = urllib.request.Request(base + path, json.dumps(body).encode(), h)
    try:
        return json.load(urllib.request.urlopen(r, timeout=20))
    except urllib.error.HTTPError as e:
        if e.code == expect: return json.load(e)
        raise

def totp(secret, off=0):
    key = base64.b32decode(secret + "=" * (-len(secret) % 8))
    h = hmac.new(key, struct.pack(">Q", int(time.time()) // 30 + off), hashlib.sha1).digest()
    o = h[-1] & 15
    return f"{(struct.unpack('>I', h[o:o+4])[0] & 0x7fffffff) % 1000000:06d}"

try:
    out = subprocess.run([f"{B}/ferretlink-server", "add-tech", "tester", "--admin"], env=env, capture_output=True, text=True)
    code = re.search(r"\b[A-Z0-9]{4,}(?:-[A-Z0-9]{4,})+\b", out.stdout + out.stderr).group(0)
    server = subprocess.Popen([f"{B}/ferretlink-server"], env=env, stdout=subprocess.DEVNULL, stderr=open(f"{T}/server.log", "w"))
    procs.append(server); time.sleep(1)
    step = post("/tech/setup", {"username": "tester", "setup_code": code})
    secret = step["secret"]
    pw = "throwaway-" + os.urandom(8).hex()
    post("/tech/setup", {"username": "tester", "setup_code": code, "password": pw, "code": totp(secret, -1)})
    tok = post("/tech/login", {"username": "tester", "password": pw, "code": totp(secret, 0), "client": "app"})["token"]
    tok2 = None

    def tech(token, *msgs, wait=1200):
        e = dict(os.environ, FERRETLINK_URL=ws + "/tech/ws", FERRETLINK_TOKEN=token, FERRETLINK_WAIT_MS=str(wait))
        r = subprocess.run([f"{B}/techjson", *[json.dumps(m) for m in msgs]], env=e, capture_output=True, text=True, timeout=60)
        return [json.loads(l) for l in r.stdout.splitlines() if l.startswith("{")]

    # --- password change
    new = "another-" + os.urandom(8).hex()
    r = post("/tech/password", {"current": "wrong-password-xx", "code": totp(secret, 1), "new": new}, tok, expect=400)
    check("wrong" in r.get("reason", ""), "change refused with a wrong current password", r)
    r = post("/tech/password", {"current": pw, "code": totp(secret, 1), "new": "short"}, tok, expect=400)
    check("at least" in r.get("reason", ""), "change refused for a short password", r)
    r = post("/tech/password", {"current": pw, "code": totp(secret, 1), "new": new}, tok)
    check(r.get("ok") is True, "password changed")
    r = post("/tech/login", {"username": "tester", "password": pw, "code": "000000", "client": "app"}, expect=401)
    check("reason" in r, "old password no longer works")
    time.sleep(31)  # each authenticator code works once
    tok = post("/tech/login", {"username": "tester", "password": new, "code": totp(secret, 1), "client": "app"})["token"]
    check(bool(tok), "new password works")

    # --- licence and branding
    first = tech(tok)
    ls = [m for m in first if m["type"] == "licence_state"]
    check(ls and ls[0]["licence"]["state"] == "free" and not ls[0]["branding"]["name"], "starts as the free edition", first[:3])
    brand = {"name": "Acme Support", "colour": "#1a7f5a", "logo": "", "support": "Call 01234"}
    got = tech(tok, {"type": "set_branding", "branding": brand})
    check(any(m["type"] == "error" and "licence" in m["reason"] for m in got), "branding refused without a licence", got)
    bj = json.load(urllib.request.urlopen(base + "/branding.json"))
    check(bj["name"] == "" and bj["powered_by"] is True and not bj["licensed"], "public branding is Ferret Link's on the free edition", bj)
    if os.path.exists(KEY):
        lic = subprocess.run([f"{B}/ferretlink-licence", "sign", KEY, "--id", "FL-E2E", "--customer", "Acme Ltd", "--model", "technician", "--seats", "1", "--days", "30"], capture_output=True, text=True).stdout.strip()
        got = tech(tok, {"type": "set_licence", "text": "FLLIC1.garbage.garbage"})
        check(any(m["type"] == "error" for m in got), "garbage licence refused", got)
        got = tech(tok, {"type": "set_licence", "text": lic})
        ls = [m for m in got if m["type"] == "licence_state"][-1]
        check(ls["licence"]["state"] == "valid" and ls["licence"]["customer"] == "Acme Ltd" and ls["licence"]["used"] == 1, "licence installs", ls)
        got = tech(tok, {"type": "set_branding", "branding": dict(brand, colour="red")})
        check(any(m["type"] == "error" and "colour" in m["reason"] for m in got), "bad colour refused", got)
        got = tech(tok, {"type": "set_branding", "branding": dict(brand, logo="data:text/html;base64,PHNjcmlwdD4=")})
        check(any(m["type"] == "error" and "logo" in m["reason"] for m in got), "non-image logo refused", got)
        got = tech(tok, {"type": "set_branding", "branding": brand})
        ls = [m for m in got if m["type"] == "licence_state"][-1]
        check(ls["branding"]["name"] == "Acme Support", "branding saved", ls)
        bj = json.load(urllib.request.urlopen(base + "/branding.json"))
        check(bj["name"] == "Acme Support" and bj["colour"] == "#1a7f5a" and bj["licensed"], "public branding shows it", bj)
        tech(tok, {"type": "set_licence", "text": ""})
        bj = json.load(urllib.request.urlopen(base + "/branding.json"))
        check(bj["name"] == "" and bj["powered_by"], "removing the licence switches branding back", bj)
    else:
        print("SKIP licence tests (no signing key on this machine)")
except Exception as e:
    results.append(False); print("FAIL exception:", repr(e))
finally:
    for p in procs: p.terminate()
    ok = all(results)
    print(f"{sum(results)}/{len(results)} passed")
    if not ok: print("server log:", open(f"{T}/server.log").read()[-1500:])
    shutil.rmtree(T, ignore_errors=True)
    sys.exit(0 if ok else 1)
