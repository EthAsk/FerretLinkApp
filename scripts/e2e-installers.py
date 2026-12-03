# Per-site installers and share links, against a throwaway server.
#   cargo build -p ferretlink-server -p ferretlink-agent --bins
#   FERRETLINK_BIN=target/debug FERRETLINK_DOWNLOADS=DIR python3 scripts/e2e-installers.py
# DIR holds the plain programs (see scripts/publish-installers.sh). Missing
# platforms are skipped.
import base64, hashlib, hmac, io, json, os, re, struct, subprocess, sys, tempfile, time, urllib.error, urllib.request, zipfile

B = os.environ.get("FERRETLINK_BIN") or os.path.abspath("target/debug")
DL = os.environ.get("FERRETLINK_DOWNLOADS") or os.path.abspath("target/installers")
T = tempfile.mkdtemp(prefix="fl-inst-")
PORT = 8991
base, ws = f"http://127.0.0.1:{PORT}", f"ws://127.0.0.1:{PORT}"
env = dict(os.environ, FERRETLINK_DB=f"{T}/s.db", FERRETLINK_BIND=f"127.0.0.1:{PORT}", FERRETLINK_DOWNLOAD_DIR=DL)
NEVER = 253402300799
results, procs = [], []
def check(ok, name, detail=""):
    results.append(bool(ok)); print(("PASS " if ok else "FAIL ") + name + ("" if ok else f"\n{detail}"))
def req(method, path, body=None, token=None):
    h = {"content-type": "application/json", "host": "support.example.com", "x-forwarded-proto": "https"}
    if token: h["authorization"] = "Bearer " + token
    r = urllib.request.Request(base + path, json.dumps(body).encode() if body is not None else None, h, method=method)
    try:
        with urllib.request.urlopen(r, timeout=30) as x: return x.status, x.read(), {k.lower(): v for k, v in x.headers.items()}
    except urllib.error.HTTPError as e: return e.code, e.read(), {k.lower(): v for k, v in e.headers.items()}
def jpost(path, body, token=None): return json.loads(req("POST", path, body, token)[1])
def totp(secret, off=0):
    key = base64.b32decode(secret + "=" * (-len(secret) % 8))
    h = hmac.new(key, struct.pack(">Q", int(time.time()) // 30 + off), hashlib.sha1).digest(); o = h[-1] & 15
    return f"{(struct.unpack('>I', h[o:o+4])[0] & 0x7fffffff) % 1000000:06d}"
try:
    out = subprocess.run([f"{B}/ferretlink-server", "add-tech", "tester", "--admin"], env=env, capture_output=True, text=True)
    code = re.search(r"\b[A-Z0-9]{4,}(?:-[A-Z0-9]{4,})+\b", out.stdout + out.stderr).group(0)
    procs.append(subprocess.Popen([f"{B}/ferretlink-server"], env=env, stdout=subprocess.DEVNULL, stderr=open(f"{T}/server.log", "a"))); time.sleep(1.5)
    st = jpost("/tech/setup", {"username": "tester", "setup_code": code})
    pw = "throwaway-" + os.urandom(8).hex()
    jpost("/tech/setup", {"username": "tester", "setup_code": code, "password": pw, "code": totp(st["secret"], -1)})
    tok = jpost("/tech/login", {"username": "tester", "password": pw, "code": totp(st["secret"], 0), "client": "app"})["token"]
    def tech(*msgs):
        e = dict(os.environ, FERRETLINK_URL=ws + "/tech/ws", FERRETLINK_TOKEN=tok, FERRETLINK_WAIT_MS="1200")
        r = subprocess.run([f"{B}/techjson", *[json.dumps(m) for m in msgs]], env=e, capture_output=True, text=True, timeout=60)
        return [json.loads(l) for l in r.stdout.splitlines() if l.startswith("{")]
    last = lambda m, k: [x for x in m if x["type"] == k][-1]
    tenant = last(tech(), "org")["tenants"][0]["id"]
    company = last(tech({"type": "create_org", "kind": "company", "parent_id": tenant, "name": "C"}), "org")["tenants"][0]["companies"][-1]["id"]
    site = last(tech({"type": "create_org", "kind": "site", "parent_id": company, "name": "S"}), "org")["tenants"][0]["companies"][-1]["sites"][-1]["id"]

    s, _, _ = req("POST", f"/tech/site/{site}/installer", {"platform": "macos"})
    check(s == 401, "installer download needs a sign-in", s)
    s, body, _ = req("GET", "/tech/installers", token=tok)
    have = json.loads(body); check(s == 200 and isinstance(have, list), "lists the available platforms", body)
    print("   platforms:", have)

    for p in have:
        s, body, hd = req("POST", f"/tech/site/{site}/installer", {"platform": p, "hours": 0}, tok)
        ok = s == 200 and len(body) > 1000
        if p.startswith("windows-"):
            z = zipfile.ZipFile(io.BytesIO(body)) if ok else None
            names = z.namelist() if z else []
            deploy = z.read("Deploy.ps1").decode() if z and "Deploy.ps1" in names else ""
            check(ok and {"Install FerretLink.cmd", "Deploy.ps1", "README.txt", "install.ps1", "ferretlink-service.exe"} <= set(names), f"{p}: zip has the install files", names)
            check(re.search(r"-Url 'wss://support\.example\.com/agent/ws' -Enrol '[A-Z0-9-]+'", deploy), f"{p}: Deploy.ps1 has the address and key", deploy)
        else:
            text = body.decode("latin1")
            head, _, payload = text.partition("\n__PAYLOAD__\n")
            plain = base64.b64decode(payload)
            orig = open(os.path.join(DL, {"macos": "FerretLink-macos.pkg"}.get(p, f"ferretlink-service-{p}")), "rb").read()
            check(ok and plain == orig, f"{p}: script carries the program unchanged", len(plain))
            check(re.search(r"--url 'wss://support\.example\.com/agent/ws' --enrol '[A-Z0-9-]+'", head), f"{p}: script has the address and key", head[-300:])
            check(subprocess.run(["sh", "-n"], input=head.encode(), capture_output=True).returncode == 0, f"{p}: script parses")
    keys = last(tech({"type": "list_enrol_keys"}), "enrol_keys")["keys"]
    if have:
        check(len(keys) >= len(have) and all(k["expires"] >= NEVER for k in keys), "each download made a key that never expires", keys)
        check(all(k["uses_left"] is None for k in keys), "keys can enrol any number of computers")
    s, body, _ = req("POST", f"/tech/site/{site}/installer", {"platform": "../etc/passwd"}, tok)
    check(s == 404, "unknown platform refused", s)
    s, body, _ = req("POST", f"/tech/site/99999/installer", {"platform": "macos"}, tok)
    check(s in (400, 404), "unknown site refused", s)

    # Share links
    link = jpost(f"/tech/site/{site}/link", {"label": "Acme Ltd", "days": 0, "uses": 2, "key_hours": 0}, tok)
    url = link["url"]; tokn = url.rsplit("/", 1)[1]
    check(url.startswith("https://support.example.com/install/") and link["expires"] >= NEVER, "link made, never expires", link)
    s, body, hd = req("GET", f"/install/{tokn}")
    check(s == 200 and b"install.js" in body and "default-src 'self'" in hd.get("content-security-policy", ""), "install page loads with a strict CSP", (s, hd, body[:200]))
    s, body, _ = req("GET", "/support/install.js"); check(s == 200 and b"/dl/" in body, "install script served")
    s, body, _ = req("GET", f"/install/{tokn}/info")
    info = json.loads(body); check(s == 200 and info["label"] == "Acme Ltd" and info["platforms"] == have, "link info", body)
    if have:
        p = have[0]
        for n in (1, 2):
            s, body, hd = req("GET", f"/install/{tokn}/dl/{p}")
            check(s == 200 and len(body) > 1000 and "attachment" in hd.get("content-disposition", ""), f"download {n} through the link works", (s, body[:200]))
        s, body, _ = req("GET", f"/install/{tokn}/dl/{p}")
        check(s == 404, "link stops after its two uses", s)
    link2 = jpost(f"/tech/site/{site}/link", {"label": "x", "days": 1}, tok)
    t2 = link2["url"].rsplit("/", 1)[1]
    links = json.loads(req("GET", "/tech/links", token=tok)[1])
    lid = [l for l in links if l["hint"] == t2[:4]][0]["id"]
    check(req("POST", f"/tech/link/{lid}/revoke", {}, tok)[0] == 204, "link revoked")
    check(req("GET", f"/install/{t2}/info")[0] == 404, "revoked link no longer works")
    check(req("GET", "/install/" + "a" * 28 + "/info")[0] == 404, "made-up link refused")
    check(req("GET", "/tech/links")[0] == 401, "link list needs a sign-in")
    check(req("POST", f"/tech/site/{site}/link", {}, None)[0] == 401, "making a link needs a sign-in")
finally:
    for p in procs: p.terminate()
print(f"{sum(results)}/{len(results)} passed"); sys.exit(0 if all(results) else 1)
