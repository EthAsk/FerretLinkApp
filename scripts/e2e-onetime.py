# End-to-end test of one-time support sessions on a throwaway server.
#   cargo build -p ferretlink-server -p ferretlink-agent --bins
#   python3 scripts/e2e-onetime.py
import base64, hashlib, hmac, io, json, os, re, shutil, struct, subprocess, sys, tempfile, time, urllib.parse, urllib.request, urllib.error, zipfile

B = os.environ.get("FERRETLINK_BIN") or os.path.abspath("target/debug")
T = tempfile.mkdtemp(prefix="fl-ot-")
PORT = 8979
base, ws = f"http://127.0.0.1:{PORT}", f"ws://127.0.0.1:{PORT}"
os.makedirs(f"{T}/runners")
with zipfile.ZipFile(f"{T}/runners/linux-x86_64.zip", "w") as z:
    z.writestr("ferretlink-support", "#!/bin/sh\necho hi\n")
env = dict(os.environ, FERRETLINK_DB=f"{T}/server.db", FERRETLINK_BIND=f"127.0.0.1:{PORT}", FERRETLINK_RUNNER_DIR=f"{T}/runners")
results, procs = [], []

def check(ok, name, detail=""):
    results.append(bool(ok)); print(("PASS " if ok else "FAIL ") + name + ("" if ok else f"\n{detail}"))

def http(method, path, body=None, token=None, form=False):
    h = {}
    data = None
    if body is not None:
        data = urllib.parse.urlencode(body).encode() if form else json.dumps(body).encode()
        h["content-type"] = "application/x-www-form-urlencoded" if form else "application/json"
    if token: h["authorization"] = "Bearer " + token
    r = urllib.request.Request(base + path, data, h, method=method)
    try:
        resp = urllib.request.urlopen(r, timeout=20)
        return resp.status, resp.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()

def totp(secret, off=0):
    key = base64.b32decode(secret + "=" * (-len(secret) % 8))
    h = hmac.new(key, struct.pack(">Q", int(time.time()) // 30 + off), hashlib.sha1).digest()
    o = h[-1] & 15
    return f"{(struct.unpack('>I', h[o:o+4])[0] & 0x7fffffff) % 1000000:06d}"

try:
    out = subprocess.run([f"{B}/ferretlink-server", "add-tech", "tester", "--admin"], env=env, capture_output=True, text=True)
    code = re.search(r"\b[A-Z0-9]{4,}(?:-[A-Z0-9]{4,})+\b", out.stdout + out.stderr).group(0)
    procs.append(subprocess.Popen([f"{B}/ferretlink-server"], env=env, stdout=subprocess.DEVNULL, stderr=open(f"{T}/server.log", "w")))
    time.sleep(1)
    step = json.loads(http("POST", "/tech/setup", {"username": "tester", "setup_code": code})[1])
    pw = "throwaway-" + os.urandom(8).hex()
    http("POST", "/tech/setup", {"username": "tester", "setup_code": code, "password": pw, "code": totp(step["secret"], -1)})
    tok = json.loads(http("POST", "/tech/login", {"username": "tester", "password": pw, "code": totp(step["secret"], 0), "client": "app"})[1])["token"]

    def tech(*msgs, wait=1200):
        e = dict(os.environ, FERRETLINK_URL=ws + "/tech/ws", FERRETLINK_TOKEN=tok, FERRETLINK_WAIT_MS=str(wait))
        r = subprocess.run([f"{B}/techjson", *[json.dumps(m) for m in msgs]], env=e, capture_output=True, text=True, timeout=60)
        return [json.loads(l) for l in r.stdout.splitlines() if l.startswith("{")]
    def last(msgs, kind):
        return [m for m in msgs if m["type"] == kind][-1]

    org = last(tech(), "org")
    tenant = org["tenants"][0]["id"]
    org = last(tech({"type": "create_org", "kind": "company", "parent_id": tenant, "name": "C"}), "org")
    company = org["tenants"][0]["companies"][-1]["id"]
    org = last(tech({"type": "create_org", "kind": "site", "parent_id": company, "name": "S"}), "org")
    site = org["tenants"][0]["companies"][-1]["sites"][-1]["id"]

    got = tech({"type": "create_one_time", "site_id": 99999, "label": "x"})
    check(any(m["type"] == "error" for m in got), "code refused for a missing site", got)
    got = tech({"type": "create_one_time", "site_id": site, "label": "Sam at Acme"})
    made = last(got, "one_time_created")
    ot = made["code"]
    check(re.fullmatch(r"\d{6}", ot) and made["label"] == "Sam at Acme", "makes a 6-digit code", made)
    check(any(c["label"] == "Sam at Acme" and c["device_id"] is None for c in last(got, "one_time")["codes"]), "code listed as waiting")

    s, b = http("GET", "/support"); check(s == 200 and b"Support code" in b, "support page served")
    s, b = http("POST", "/support/check", {"code": "000000" if ot != "000000" else "111111"}); check(s == 404, "wrong code refused", (s, b))
    s, b = http("POST", "/support/check", {"code": ot}); j = json.loads(b)
    check(s == 200 and j["label"] == "Sam at Acme" and j["platforms"] == [{"platform": "linux-x86_64"}], "right code accepted, platforms listed", (s, b))
    s, b = http("POST", "/support/download", {"code": ot, "platform": "linux-x86_64"}, form=True)
    z = zipfile.ZipFile(io.BytesIO(b)) if s == 200 else None
    names = z.namelist() if z else []
    settings = json.loads(z.read("ferretlink-run.json")) if z and "ferretlink-run.json" in names else {}
    check(s == 200 and "ferretlink-support" in names and settings.get("code") == ot and settings.get("url", "").endswith("/agent/ws"), "download is the tool plus a settings file with the code", (s, names, settings))
    s, b = http("POST", "/support/download", {"code": ot, "platform": "../../etc/passwd"}, form=True); check(s == 400, "bad platform name refused", s)
    s, b = http("POST", "/support/download", {"code": ot, "platform": "windows-x86_64"}, form=True); check(s == 404, "missing platform refused", s)

    renv = dict(os.environ, FERRETLINK_URL=ws + "/agent/ws", FERRETLINK_CREDENTIALS_FILE=f"{T}/cred.json")
    r = subprocess.run([f"{B}/redeemcli", ot], env=renv, capture_output=True, text=True, timeout=30)
    dev = r.stdout.strip()
    check(r.returncode == 0 and len(dev) > 20 and os.path.exists(f"{T}/cred.json"), "tool redeems the code for credentials", r.stderr)
    r = subprocess.run([f"{B}/redeemcli", ot], env=dict(renv, FERRETLINK_CREDENTIALS_FILE=f"{T}/cred2.json"), capture_output=True, text=True, timeout=30)
    check(r.returncode != 0 and not os.path.exists(f"{T}/cred2.json"), "a code works only once", r.stdout)
    s, b = http("POST", "/support/check", {"code": ot}); check(s == 404, "used code no longer accepted on the page", s)

    devs = last(tech({"type": "list_devices"}), "devices")["devices"]
    d = [x for x in devs if x["device_id"] == dev]
    check(d and d[0]["temporary"] and d[0]["site_id"] == site, "temporary device appears in the site", devs)
    codes = last(tech({"type": "list_one_time"}), "one_time")["codes"]
    mine = [c for c in codes if c["device_id"] == dev]
    check(mine, "listed as in progress", codes)
    got = tech({"type": "end_one_time", "id": mine[0]["id"]})
    devs = last(tech({"type": "list_devices"}), "devices")["devices"]
    check(not any(x["device_id"] == dev for x in devs), "ending the session removes the device", devs)
    r = subprocess.run([f"{B}/techjson", json.dumps({"type": "list_devices"})], env=dict(os.environ, FERRETLINK_URL=ws + "/tech/ws", FERRETLINK_TOKEN=tok, FERRETLINK_WAIT_MS="500"), capture_output=True, text=True)
    code2 = last(tech({"type": "create_one_time", "site_id": site, "label": ""}), "one_time_created")["code"]
    cid = [c for c in last(tech({"type": "list_one_time"}), "one_time")["codes"] if c["device_id"] is None][0]["id"]
    tech({"type": "end_one_time", "id": cid})
    s, b = http("POST", "/support/check", {"code": code2}); check(s == 404, "a cancelled code stops working", s)

    # Guessing is limited: after enough wrong codes this address is blocked.
    statuses = [http("POST", "/support/check", {"code": f"{900000 + i}"})[0] for i in range(14)]
    check(429 in statuses, "wrong guesses get blocked", statuses)
finally:
    for p in procs: p.terminate()
    if not all(results): print("server log:", open(f"{T}/server.log").read()[-1500:])
    print(f"{sum(results)}/{len(results)} passed")
    shutil.rmtree(T, ignore_errors=True)
    sys.exit(0 if all(results) and results else 1)
