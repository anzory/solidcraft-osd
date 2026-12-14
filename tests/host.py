"""Exercise both packaged plugins in an isolated SolidCraft CLI session."""
import hashlib
import json
import math
import os
import struct
from pathlib import Path
import subprocess
import tempfile
import zipfile

from read_osd import Osd

ROOT = Path(__file__).resolve().parents[1]
EXAMPLES = ROOT / "examples"
CLI = os.environ.get("SOLIDCRAFT_CLI", "solidcraft-cli")


def command(command_id, **kwargs):
    return {"command": command_id, "params": kwargs}


def export(path, **options):
    return command("file.export", path=str(path), options=options)


def batch(path, **options):
    return command("file.export", path=str(path), format="solidcraft-osd.batch", options=options)


def check_set(run, directory):
    src = EXAMPLES / "OSD-Set.zip"
    before = hashlib.sha256(src.read_bytes()).digest()
    project = directory / "Набор.sc"
    images = EXAMPLES / "MachineMaker" / "MiniMill-Spindle" / "Images"
    originals = {p.name: Osd(p) for p in images.glob("*.osd")}
    opened, tree, state = run([
        command("file.import", path=str(src)),
        command("component.list", compact=True, bodies=True),
        command("document.inspect", timeline="summary", measure=True)
    ], save=project)
    info = opened["loss_report"]["details"]
    assert info["solid"] and info["bodies"] == 16 and len(info["sources"]) == 4
    assert {c["name"]:len(c["bodies"]) for c in tree["components"] if c["id"]} == {
        name:len(obj.groups) for name, obj in originals.items()
    }
    assert len(state["bodies"]) == 16 and all(b["closed"] for b in state["bodies"])
    assert not any(t.get("error") for t in state["timeline"])
    folder, archive = directory / "Папка", directory / "Набор.zip"
    saved, zipped = run([batch(folder), batch(archive)], project)
    assert len(saved["files"]) == 4 and len(zipped["files"]) == 1
    assert {p.name for p in folder.iterdir()} == set(originals)
    with zipfile.ZipFile(archive) as z:
        assert set(z.namelist()) == set(originals) and z.testzip() is None
        for name, obj in originals.items():
            f = folder / name
            assert z.read(name) == f.read_bytes()
            result = Osd(f)
            assert len(result.groups) == len(obj.groups)
            assert math.dist(result.bounds, obj.bounds) < 1e-4
    reloaded, = run([command("file.import", path=str(archive))])
    assert len(reloaded["loss_report"]["details"]["sources"]) == 4
    forbidden = directory / "unexpected.osd"
    run([export(forbidden)], project, error="Набор OSD")
    assert not forbidden.exists()
    run([batch(directory / "bad", combine=True)], project, error="not an input")
    conflict = directory / "Conflict"
    conflict.mkdir()
    target = conflict / "0004_Head.osd"
    target.write_bytes(b"keep")
    run([batch(conflict)], project, error="0004_Head.osd")
    assert list(conflict.iterdir()) == [target] and target.read_bytes() == b"keep"
    changed = directory / "Changed"
    cut = command("solid.cylinder", base=[55,0,-49], radius=3, height=10,
                  operation="cut", targets=["0003_Table"])
    edit, _ = run([cut, batch(changed)], project)
    assert edit["changed_bodies"] == ["0003_Table"]
    assert {p.name for p in changed.iterdir()} == set(originals)
    for name in originals:
        if name != "0003_Table.osd":
            assert (changed/name).read_bytes() == (folder/name).read_bytes()
    table = Osd(changed / "0003_Table.osd")
    assert table.bounds == originals["0003_Table.osd"].bounds
    assert 220 < originals["0003_Table.osd"].volume - table.volume < 230
    assert hashlib.sha256(src.read_bytes()).digest() == before
    print("Set | 4 OSD -> 4 components, 16 solids -> save, reopen, edit -> 4 files, 3 unchanged")

    mixed = directory / "Разные.zip"
    with zipfile.ZipFile(mixed, "w", compression=zipfile.ZIP_DEFLATED) as z:
        z.write(EXAMPLES/"Bracket.osd","folder/Тело.osd")
        z.write(ROOT/"importer/package/tests/one-hole.osd","open.OSD")
        z.writestr("ignore.txt", "No geometry")
    mixed_out = directory/"Mixed"
    reply, _ = run([command("file.import", path=str(mixed)), batch(mixed_out)])
    assert [v["solid"] for v in reply["loss_report"]["details"]["sources"]] == [True, False]
    assert {f.name for f in mixed_out.iterdir()} == {"Тело.osd","open.OSD"}
    assert len(Osd(mixed_out/"open.OSD").triangles) == 11
    for extra, error in [("dup/тело.osd", "Повторяется"), ("broken.osd", "broken.osd")]:
        with zipfile.ZipFile(mixed, "w") as z:
            z.write(EXAMPLES/"Bracket.osd","Тело.osd")
            z.writestr(extra, b"bad")
        run([command("file.import", path=str(mixed))], error=error)
    print("Set | mixed meshes/solids, nested names, Cyrillic, duplicate and corrupt input OK")


def check_large_mesh(run, directory):
    # 10,201 vertices, 20,000 triangles, and no seam on the interior of the grid.
    data = bytearray((EXAMPLES / "Bracket.osd").read_bytes()[:319])
    struct.pack_into("<6d", data, 106, 0, 0, 0, 100, 100, 0)
    for i in range(100):
        for j in range(100):
            for dx, dy in [(0,0),(1,0),(1,1),(1,1),(0,1),(0,0)]:
                data.extend(struct.pack("<B3fB3f", 2,0,0,1,3,i+dx,j+dy,0))
    data.extend(struct.pack("<4B3f", 1,5,0,4,0,0,0))
    original = directory / "Grid.osd"
    original.write_bytes(data)
    archive = directory / "Grid.zip"
    with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as z:
        z.write(original, original.name)
        z.write(EXAMPLES / "Bracket.osd","Other.osd")
    saved = directory / "large.sc"
    reply, = run([command("file.import",path=str(archive))], save=saved)
    sources = reply["loss_report"]["details"]["sources"]
    assert sources[0]["bodies"] > 1 and not sources[0]["solid"] and sources[1]["solid"]
    target = directory / "Large"
    single = directory / "one-grid.osd"
    run([batch(target),export(single, component="Grid.osd")], saved)
    assert {file.name for file in target.iterdir()} == {"Grid.osd", "Other.osd"}
    for path in (single, target / "Grid.osd"):
        obj = Osd(path)
        assert obj.triangles == Osd(original).triangles
        assert len(obj.lines) == 400 and len(obj.groups) == 1
    print("Large mesh | 20,000 triangles, unchanged winding and exactly 400 outer edges")


def check_import(run, directory):
    manifest = json.loads((ROOT / "importer/package/plugin.json").read_text(encoding="utf-8"))
    package = ROOT / "dist" / f"{manifest['id']}-{manifest['version']}.zip"
    dry, = run([command("plugin.install", path=str(package), dry_run=True)])
    assert sorted(dry["entries"]) == ["solidcraft-osd-import.batch","solidcraft-osd-import.open"] and not any(dry["permissions"].values())
    assert set(dry["capabilities"]) == {"formats@0.2", "evaluate@0.2"}
    assert dry["archive"] == hashlib.sha256(package.read_bytes()).hexdigest()
    run([command("plugin.install", path=str(package), approval=dry["approval"], archive=dry["archive"])])

    def load(path, **options):
        return command("file.import", path=str(path), options=options)

    inspect = command("document.inspect", timeline="summary", measure=True)
    images = EXAMPLES / "MachineMaker" / "MiniMill-Spindle" / "Images"
    for path, count in zip(sorted(images.glob("*.osd")), (6,3,1,6), strict=True):
        opened, state = run([load(path), inspect])
        assert opened["errors"] == 0 and opened["loss_report"]["details"]["solid"]
        assert len(state["bodies"]) == count
        assert all(b["closed"] and b["kernel"]["shells"] == 1 for b in state["bodies"])
        assert not any(t.get("error") for t in state["timeline"])
    for name in ("Bracket.osd","Bracket-TheCAM.osd"):
        result, state = run([load(EXAMPLES/name), inspect])
        assert result["loss_report"]["details"]["solid"]
        assert state["bodies"][0]["face_types"] == {"plane":8,"cylinder":1}
    for repair in (False,True):
        path = ROOT / "importer/package/tests/one-hole.osd"
        result, = run([load(path, repair=repair)])
        assert result["loss_report"]["details"]["solid"] == repair
    src = images / "0003_Table.osd"
    dst = directory / "Table-edited.osd"
    prior = hashlib.sha256(src.read_bytes()).digest()
    mesh_only = directory / "Table-mesh.osd"
    raw, _ = run([load(src, solid=False), export(mesh_only, color="#6897B5")])
    assert not raw["loss_report"]["details"]["solid"]
    assert Osd(mesh_only).triangles == Osd(src).triangles
    open_mesh = directory / "open.osd"
    fallback, _ = run([load(ROOT / "importer/package/tests/one-hole.osd"), export(open_mesh)])
    assert not fallback["loss_report"]["details"]["solid"]
    assert len(Osd(open_mesh).triangles) == 11
    cut = command("solid.cylinder",base=[55,0,-49],radius=3,height=10,
                  operation="cut",targets=["0003_Table"])
    _, before, changed, after, _ = run([load(src),inspect,cut,inspect,export(dst,color="#6897B5")])
    assert changed["changed_bodies"] == ["0003_Table"]
    assert hashlib.sha256(src.read_bytes()).digest() == prior
    assert dst.read_bytes() == (EXAMPLES/"Reimport"/"Table-edited.osd").read_bytes()
    edited = Osd(dst)
    edited.check_closed()
    for z in (-48, -40):
        rim = [(x, y) for x, y, h in edited.vertices
               if h == z and abs(math.hypot(x-55, y)-3) < 1e-5]
        assert len(rim) >= 16
    again, state = run([load(dst),inspect])
    assert again["loss_report"]["details"]["solid"]
    original, = before["bodies"]
    assert math.isclose(original["volume_mm3"],67200)
    for model in (after,state):
        table, = model["bodies"]
        assert table["bbox"] == original["bbox"] and table["closed"]
        assert table["face_types"] == {"plane":22,"cylinder":1}
        assert math.isclose(table["volume_mm3"],67200 - math.pi*3**2*8,abs_tol=0.001)
    for file, target in [("Table.sc",before),("Table-edited.sc",after)]:
        saved, = run([inspect], EXAMPLES/"Reimport"/file)
        assert saved["bodies"][0]["face_types"] == target["bodies"][0]["face_types"]
        assert saved["bodies"][0]["bbox"] == target["bodies"][0]["bbox"]
    print("OSD import | 16 MiniMill solids, both headers, repair, table edit and reimport verified")


def exercise(directory):
    env = os.environ.copy()
    for key in ("LOCALAPPDATA", "APPDATA", "SOLIDCRAFT_SETTINGS_DIR"):
        isolated = directory / key
        isolated.mkdir()
        env[key] = str(isolated)

    def run(commands, source=None, error=None, save=None):
        args = [CLI, "run", "-", "--results", "--plugins-dir", str(directory/"plugins"),
                "--param-check", "strict"]
        if source:
            args += ["--in", str(source)]
        if save:
            args += ["--save",str(save)]
        result = subprocess.run(args, cwd=directory, env=env, encoding="utf-8",
                                input=json.dumps({"commands": commands}), capture_output=True)
        if error is not None:
            assert result.returncode and error in result.stderr, (result.stderr, result.stdout)
            return
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)

    manifest = json.loads((ROOT / "package/plugin.json").read_text(encoding="utf-8"))
    archive = ROOT / "dist" / f"{manifest['id']}-{manifest['version']}.zip"
    dry, = run([command("plugin.install", path=str(archive), dry_run=True)])
    assert dry["id"] == "solidcraft-osd" and sorted(dry["entries"]) == [
        "solidcraft-osd.batch", "solidcraft-osd.write"]
    assert sorted(dry["commands"]) == ["component.list", "model.mesh"]
    assert dry["capabilities"] == ["formats@0.2"]
    assert not any(dry["permissions"].values())
    assert dry["archive"] == hashlib.sha256(archive.read_bytes()).hexdigest()
    run([command("plugin.install", path=str(archive), approval=dry["approval"], archive=dry["archive"])])

    native = directory / "модель.osd"
    step = directory / "step.osd"
    first = (EXAMPLES / "Bracket.osd").read_bytes()
    second = (EXAMPLES / "Bracket-TheCAM.osd").read_bytes()
    assert first.startswith(b"+SprutCAM") and second.startswith(b"+ The CAM")
    assert first[9:] == second[9:]
    bracket = None
    for target, source in ((native, EXAMPLES/"Bracket.sc"), (step, EXAMPLES/"Bracket.step")):
        options = {"color": "#478AB8"}
        if target == step:
            options.update(component="Bracket", local=True)
        before, reply, after = run([command("document.inspect", timeline=False),
                                    export(target, **options),
                                    command("document.inspect", timeline=False)], source)
        assert before == after
        assert reply["format"] == "solidcraft-osd.write"
        assert reply["bytes"] == target.stat().st_size
        obj = Osd(target)
        obj.check_closed()
        assert obj.bounds == (-12, 7, 3, 38, 37, 15)
        assert obj.signature.startswith("+SprutCAM")
        assert math.dist(obj.colors[0], [71/255, 138/255, 184/255]) < 1e-6
        exact = (50*30 - 10*7 - math.pi*4**2)*12
        assert math.isclose(obj.volume, exact, rel_tol=0.001), obj
        # Both circular rims are centered at (-2,16), away from the centroid.
        for z in (3, 15):
            rim = [(x, y) for x, y, h in obj.vertices
                   if h == z and abs(math.hypot(x+2, y-16)-4) < 1e-5]
            assert len(rim) >= 16
        if bracket is None:
            bracket = obj
            sample = Osd(EXAMPLES/"Bracket.osd")
            assert sample.vertices == obj.vertices and sample.bounds == obj.bounds
            assert set(sample.lines) == set(obj.lines)
        else:
            assert bracket.vertices == obj.vertices
            assert set(bracket.lines) == set(obj.lines)
            assert math.isclose(bracket.volume, obj.volume, rel_tol=1e-7)
        print(source.name, obj)

    whole, moving, local = (directory/name for name in ("assembly.osd", "moving.osd", "local.osd"))
    repeated = directory / "Repeated"
    run([command("solid.box", length=30, width=20, height=10, corner=[-2,3,7], body_name="Block"),
         command("component.create", name="Slide", grounded=False),
         command("solid.box", length=10, width=5, height=7, body_name="Pad"),
         command("occurrence.move", occurrence="Slide:1",
                 to={"position": [100,22,10], "axis": [0,0,1], "angle": "90 deg"}),
         command("occurrence.copy", occurrence="Slide:1", translate=[20,0,0]),
         export(whole, combine=True),
         export(moving, component="Slide", combine=True),
         export(local, body="Pad", local=True, signature="The CAM"),
         batch(repeated)])
    children = {f.name: Osd(f) for f in repeated.iterdir()}
    assert set(children) == {"Block.osd", "Pad.osd", "Pad_2.osd"}
    assert set.union(*(part.vertices for part in children.values())) == Osd(whole).vertices
    assert math.isclose(sum(o.volume for o in children.values()), 6700)
    assert sorted(o.bounds[0] for o in children.values()) == [-2, 95, 115]
    international = directory / "Unicode"
    run([command("component.create", name="Стол"),
         command("solid.box", length=4, width=5, height=2, body_name="Плита"),
         batch(international, signature="The CAM")])
    unicode_parts = {f.name: Osd(f) for f in international.iterdir()}
    assert list(unicode_parts) == ["Плита.osd"]
    assert next(iter(unicode_parts.values())).signature.startswith("+ The CAM")
    for path, groups, bounds, volume in [
        (whole, 3, (-2,3,7,120,32,17), 6700),
        (moving, 2, (95,22,10,120,32,17), 700),
        (local, 1, (0,0,0,10,5,7), 350)
    ]:
        obj = Osd(path)
        obj.check_closed()
        assert len(obj.groups) == groups
        assert len(obj.triangles) == len(obj.lines) == groups*12
        assert obj.bounds == bounds and math.isclose(obj.volume, volume)
        assert obj.signature.startswith("+ The CAM" if path == local else "+SprutCAM")
        print(path.name, obj)

    protected = directory / "existing.osd"
    protected.write_bytes(b"keep")
    run([export(protected, body="MissingBody")], EXAMPLES/"Bracket.sc", error="MissingBody")
    assert protected.read_bytes() == b"keep"
    check_import(run, directory)
    check_set(run, directory)
    check_large_mesh(run, directory)
    print("PASS | geometry, frames, colors, signatures, unchanged model and failed-write rollback")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run without -O so assertions check the stream.")
    with tempfile.TemporaryDirectory(prefix="sc-osd-") as tmp:
        exercise(Path(tmp))
