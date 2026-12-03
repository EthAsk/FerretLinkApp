# End-to-end test of the real runner (FerretLink Client in one-time mode) on this computer
# against a throwaway server. A window opens briefly.
#   cargo build -p ferretlink-server -p ferretlink-agent --bins && cargo build -p ferretlink-endpoint --features custom-protocol
#   cargo build -p ferretlink-server -p ferretlink-agent --bins
#   python3 scripts/e2e-onetime.py
import base64, hashlib, hmac, io, json, os, re, shutil, struct, subprocess, sys, tempfile, time, urllib.parse, urllib.request, urllib.error, zipfile

B = os.path.abspath("target/debug")
T = tempfile.mkdtemp(prefix="fl-ot-")
PORT = 8980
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
    ot = last(tech({"type": "create_one_time", "site_id": site, "label": "runner test"}), "one_time_created")["code"]

    run = f"{T}/run"; os.makedirs(run)
    exe = f"{run}/FerretLink Support"
    shutil.copy(f"{os.path.abspath('target/debug')}/ferretlink-endpoint", exe)
    json.dump({"url": ws + "/agent/ws", "code": ot, "label": "runner test"}, open(f"{run}/ferretlink-run.json", "w"))
    p = subprocess.Popen([exe], env=dict(os.environ, FERRETLINK_URL=""), stdout=subprocess.DEVNULL, stderr=open(f"{T}/runner.log", "w"))
    time.sleep(6)
    devs = last(tech({"type": "list_devices"}), "devices")["devices"]
    d = [x for x in devs if x.get("temporary")]
    check(p.poll() is None and d and d[0]["online"] and d[0]["site_id"] == site, "runner started, redeemed its code and is online as a temporary device", (p.poll(), devs, open(f"{T}/runner.log").read()[-500:]))
    check(not [c for c in last(tech({"type": "list_one_time"}), "one_time")["codes"] if c["device_id"] is None], "code is used up")
    dev = d[0]["device_id"] if d else ""
    # The technician ends the session: the runner exits and removes itself.
    cid = [c for c in last(tech({"type": "list_one_time"}), "one_time")["codes"] if c["device_id"] == dev][0]["id"]
    tech({"type": "end_one_time", "id": cid})
    for _ in range(20):
        if p.poll() is not None: break
        time.sleep(0.5)
    check(p.poll() is not None, "runner quits when the technician ends the session", open(f"{T}/runner.log").read()[-500:])
    time.sleep(1)
    check(not os.path.exists(exe) and not os.path.exists(f"{run}/ferretlink-run.json"), "it removed its own program and settings file", os.listdir(run))
    check(not [f for f in os.listdir(tempfile.gettempdir()) if f.startswith("ferretlink-run-")], "it removed its temporary credentials")
finally:
    for p in procs: p.terminate()
    try:
        if p.poll() is None: p.kill()
    except Exception: pass
    if not all(results): print("server log:", open(f"{T}/server.log").read()[-1500:])
    print(f"{sum(results)}/{len(results)} passed")
    shutil.rmtree(T, ignore_errors=True)
    sys.exit(0 if all(results) and results else 1)
