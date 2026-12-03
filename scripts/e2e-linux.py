# End-to-end test of the headless Linux service: a throwaway server and device
# on a localhost port with temporary data, driven as a technician. No root.
#   cargo build -p ferretlink-server -p ferretlink-service -p ferretlink-agent --bins
#   python3 scripts/e2e-linux.py
import base64, hashlib, hmac, json, os, shutil, struct, subprocess, sys, tempfile, time, urllib.request

B = os.environ.get("FERRETLINK_BIN") or os.path.abspath("target/debug")
T = tempfile.mkdtemp(prefix="fl-e2e-")
PORT = 8977
base, ws = f"http://127.0.0.1:{PORT}", f"ws://127.0.0.1:{PORT}"
env = dict(os.environ, FERRETLINK_DB=f"{T}/server.db", FERRETLINK_BIND=f"127.0.0.1:{PORT}")
procs, results = [], []

def check(ok, name, detail=""):
    results.append(bool(ok))
    print(("PASS " if ok else "FAIL ") + name + ("" if ok else f"\n{detail}"))

def post(path, body):
    r = urllib.request.Request(base + path, json.dumps(body).encode(), {"content-type": "application/json"})
    return json.load(urllib.request.urlopen(r, timeout=20))

def totp(secret):
    key = base64.b32decode(secret + "=" * (-len(secret) % 8))
    h = hmac.new(key, struct.pack(">Q", int(time.time()) // 30), hashlib.sha1).digest()
    o = h[-1] & 15
    return f"{(struct.unpack('>I', h[o:o+4])[0] & 0x7fffffff) % 1000000:06d}"

try:
    out = subprocess.run([f"{B}/ferretlink-server", "add-tech", "tester", "--admin"], env=env, capture_output=True, text=True)
    import re
    code = re.search(r"\b[A-Z0-9]{4,}(?:-[A-Z0-9]{4,})+\b", out.stdout + out.stderr).group(0)
    server = subprocess.Popen([f"{B}/ferretlink-server"], env=env, stdout=subprocess.DEVNULL, stderr=open(f"{T}/server.log", "w"))
    procs.append(server)
    time.sleep(1)
    step = post("/tech/setup", {"username": "tester", "setup_code": code})
    pw = "throwaway-" + os.urandom(8).hex()
    post("/tech/setup", {"username": "tester", "setup_code": code, "password": pw, "code": totp(step["secret"])})
    time.sleep(31)  # each authenticator code works once
    token = post("/tech/login", {"username": "tester", "password": pw, "code": totp(step["secret"]), "client": "app"})["token"]
    tenv = dict(os.environ, FERRETLINK_URL=ws + "/tech/ws", FERRETLINK_TOKEN=token, FERRETLINK_WAIT_MS="1500")

    def tech(*msgs, wait=1500):
        r = subprocess.run([f"{B}/techjson", *[json.dumps(m) for m in msgs]], env=dict(tenv, FERRETLINK_WAIT_MS=str(wait)), capture_output=True, text=True, timeout=60)
        return [json.loads(l) for l in r.stdout.splitlines() if l.startswith("{")]
    def last(msgs, kind):
        return [m for m in msgs if m["type"] == kind][-1]

    tenant = last(tech(), "org")["tenants"][0]["id"] if last(tech(), "org")["tenants"] else None
    if tenant is None:
        tenant = last(tech({"type": "create_org", "kind": "tenant", "parent_id": 0, "name": "T"}), "org")["tenants"][0]["id"]
    org = last(tech({"type": "create_org", "kind": "company", "parent_id": tenant, "name": "C"}), "org")
    company = org["tenants"][0]["companies"][-1]["id"]
    org = last(tech({"type": "create_org", "kind": "site", "parent_id": company, "name": "S"}), "org")
    site = org["tenants"][0]["companies"][-1]["sites"][-1]["id"]
    key = last(tech({"type": "create_enrol_key", "site_id": site, "hours": 1, "uses": 1}), "enrol_key_created")["key"]

    os.makedirs(f"{T}/etc")
    json.dump({"url": ws + "/agent/ws", "enrol": key}, open(f"{T}/etc/config.json", "w"))
    aenv = dict(os.environ, FERRETLINK_AGENT_CONFIG_DIR=f"{T}/etc", FERRETLINK_AGENT_DATA_DIR=f"{T}/var")
    agent = subprocess.Popen([f"{B}/ferretlink-service", "run"], env=aenv, stdout=subprocess.DEVNULL, stderr=open(f"{T}/agent.log", "w"))
    procs.append(agent)
    time.sleep(4)
    devices = last(tech({"type": "list_devices"}), "devices")["devices"]
    check(len(devices) == 1 and devices[0]["online"] and devices[0]["os"] == "linux" and devices[0]["identity"], "enrols, connects, reports an identity key", devices)
    dev = devices[0]["device_id"]
    check("enrol" not in json.load(open(f"{T}/etc/config.json")) or json.load(open(f"{T}/etc/config.json"))["enrol"] is None, "enrolment key removed from settings")
    check(os.stat(f"{T}/var").st_mode & 0o777 == 0o700 and os.stat(f"{T}/var/credentials.json").st_mode & 0o077 == 0, "credentials are private")

    got = tech({"type": "run_script", "device_id": dev, "kind": "shell", "script": "echo run-$((40+2))"}, wait=3000)
    check(any(m["type"] == "run_result" and m["exit_code"] == 0 and "run-42" in m["output"] for m in got), "runs a command", got)
    got = tech({"type": "run_script", "device_id": dev, "kind": "shell", "script": "id", "as_user": True}, wait=3000)
    r = [m for m in got if m["type"] == "run_result"]
    check(bool(r) and "no signed-in user" in r[0]["output"] and "uid=" not in r[0]["output"], "refuses User Context instead of running as the service", got)

    s = subprocess.run([f"{B}/shellcli", dev, "echo shell-$((6*7)); tty"], env=tenv, capture_output=True, text=True, timeout=60)
    check("shell-42" in s.stdout and "/dev/pts/" in s.stdout, "encrypted shell session", s.stdout + s.stderr)

    f = subprocess.run([f"{B}/filescli", dev, "list", T], env=tenv, capture_output=True, text=True, timeout=60)
    check('"etc"' in f.stdout, "file transfer lists a folder", f.stdout + f.stderr)

    got = tech({"type": "remove_device", "device_id": dev}, wait=3000)
    time.sleep(2)
    check(not os.path.exists(f"{T}/var/credentials.json"), "removing the device deletes its credentials")
finally:
    for p in procs:
        p.kill()
    for log in ("agent.log",):
        if os.path.exists(f"{T}/{log}") and not all(results):
            print(open(f"{T}/{log}").read()[-2000:])
    shutil.rmtree(T, ignore_errors=True)
print(f"{sum(results)}/{len(results)} passed")
sys.exit(0 if results and all(results) else 1)
