"""Check both actual drop-downs in a disposable Windows desktop profile."""
import hashlib
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]


def verify(work):
    env = os.environ.copy()
    for key in ("LOCALAPPDATA", "APPDATA", "SOLIDCRAFT_SETTINGS_DIR",
                "SOLIDCRAFT_RECOVERY_DIR", "SOLIDCRAFT_CONTROL_DIR"):
        (work/key).mkdir()
        env[key] = str(work/key)
    token = secrets.token_hex(32)
    env["SOLIDCRAFT_CONTROL_TOKEN"] = token
    store = work/"LOCALAPPDATA/SolidCraft/plugins"
    cli = Path(shutil.which("solidcraft-cli"))

    def install(**params):
        args = [cli, "--plugins-dir", store, "--keep-plugin-approvals", "exec",
                "plugin.install", json.dumps(params)]
        return json.loads(subprocess.check_output(args, env=env, cwd=work, encoding="utf-8"))

    for folder in ("package", "importer/package"):
        data = json.loads((ROOT/folder/"plugin.json").read_text(encoding="utf-8"))
        package = ROOT/"dist"/f"{data['id']}-{data['version']}.zip"
        info = install(path=str(package), dry_run=True)
        assert info["id"] == data["id"] and not any(info["permissions"].values())
        assert info["archive"] == hashlib.sha256(package.read_bytes()).hexdigest()
        assert install(path=str(package), archive=info["archive"], approval=info["approval"])["installed"]

    test = work/"Part.sc"
    shutil.copyfile(ROOT/"examples/Bracket.sc", test)
    with socket.socket() as reserve:
        reserve.bind(("127.0.0.1", 0))
        port = reserve.getsockname()[1]
    startup = subprocess.STARTUPINFO()
    startup.dwFlags |= subprocess.STARTF_USESHOWWINDOW
    startup.wShowWindow = subprocess.SW_HIDE
    proc = subprocess.Popen([cli.with_name("solidcraft.exe"), "--control", str(port), test],
                            env=env, cwd=work, startupinfo=startup)
    try:
        pointer = work/"SOLIDCRAFT_CONTROL_DIR/current.port"
        for _ in range(200):
            if pointer.is_file() and pointer.read_text().strip() == str(port):
                break
            time.sleep(.1)
        else:
            raise RuntimeError("The test desktop did not start")
        with socket.create_connection(("127.0.0.1", port), timeout=15) as conn, conn.makefile("rb") as stream:
            def rpc(method, **params):
                request = dict(id=1, token=token, method=method, params=params)
                conn.sendall((json.dumps(request)+"\n").encode())
                reply = json.loads(stream.readline())
                if not reply["ok"]:
                    raise RuntimeError(reply["error"])
                return reply["result"]

            def handles():
                rows = rpc("ui.handles")
                if isinstance(rows, dict):
                    rows = rows["handles"]
                return {h["name"]: {"x":h["x"], "y":h["y"]} for h in rows}

            def wait_for(name):
                for _ in range(120):
                    h = handles()
                    if name in h:
                        return h
                    time.sleep(.1)
                raise AssertionError(f"Missing control {name}")

            def click(name):
                point = wait_for(name)[name]
                rpc("ui.move", **point)
                time.sleep(.2)
                rpc("ui.click", **point)
                time.sleep(.4)

            for _ in range(100):
                if rpc("engine.execute", command="inspect.measure", params={}).get("bodies"):
                    break
                time.sleep(.1)
            else:
                raise RuntimeError("The copied model did not open")
            for plugin, action in [("solidcraft-osd-import", "Импорт"), ("solidcraft-osd", "Экспорт")]:
                button = f"button:plugin_group:{plugin}:0"
                click(button)
                menu = wait_for(f"menu:{action} набора OSD")
                assert f"menu:{action} одного OSD" in menu
                assert not any("Заготовка станка" in name for name in menu)
                print(f"PASS | {plugin} | {action} OSD")
                if action == "Импорт":
                    click(button)
            click("menu:Экспорт набора OSD")
            form = wait_for("plugin_dialog:cancel")
            assert "plugin_dialog:field:component" in form
            assert "plugin_dialog:field:snaps" in form
            assert not any("plugin_dialog:field:"+key in form
                           for key in ("machine_name","x_component","mcs","combine"))
            click("plugin_dialog:cancel")
            rpc("ui.documents", action="quit")
        proc.wait(timeout=20)
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=20)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run without -O.")
    with tempfile.TemporaryDirectory(prefix="sc-osd-ui-") as directory:
        verify(Path(directory))
