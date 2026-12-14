"""Independent, strict reader for this exporter's OSD subset. Python 3.10+."""
import math
import struct
import sys
from collections import Counter
from pathlib import Path


def cross(a, b):
    return tuple(a[i-2]*b[i-1] - a[i-1]*b[i-2] for i in range(3))


def sub(a, b):
    return tuple(x-y for x, y in zip(a, b))


def dot(a, b):
    return sum(x*y for x, y in zip(a, b))


class Osd:
    def __init__(self, path):
        data = Path(path).read_bytes()
        index = 0

        def read(fmt):
            nonlocal index
            value = struct.unpack_from('<' + fmt, data, index)
            index += struct.calcsize('<' + fmt)
            return value

        def expect(raw):
            nonlocal index
            assert data.startswith(raw, index), (index, raw)
            index += len(raw)

        def vector(tag):
            expect(bytes([tag]))
            xyz = read('fff')
            assert all(map(math.isfinite, xyz))
            return xyz

        self.signature = read('44s')[0].decode('ascii')
        assert self.signature in ('+SprutCAM: OpenGL stream file (version 2.00)',
                                  '+ The CAM: OpenGL stream file (version 2.00)')
        expect(bytes(57))
        assert read('IB') == (2, 6)
        self.bounds = read('6d')
        expect(bytes(16))
        expect(b'\x07')
        assert read('16d') == tuple(float(i % 5 == 0) for i in range(16))
        assert index == 299
        expect(b'\x05\x01')
        self.colors, self.triangles, self.lines = [], [], []
        self.groups = []
        self.snap_points, self.snap_lines, self.snap_arcs = [], [], []
        snap_formats = {8: ('6d', self.snap_points), 9: ('9d', self.snap_lines),
                        10: ('13d', self.snap_arcs)}

        def read_snaps(records, collect=False):
            while index < len(data) and data[index] in snap_formats:
                start = index
                tag, = read('B')
                fmt, entries = snap_formats[tag]
                values = read(fmt)
                assert all(map(math.isfinite, values)), (start, tag)
                direction = values[6:9] if tag == 9 else values[3:6]
                assert math.isclose(math.hypot(*direction), 1, rel_tol=1e-6), (start, tag)
                if tag == 9:
                    assert values[:3] != values[3:6], (start, tag)
                if tag == 10:
                    radius = values[6]
                    assert radius > 0, (start, tag)
                    for endpoint in (values[7:10], values[10:13]):
                        offset = sub(endpoint, values[:3])
                        length = math.hypot(*offset)
                        assert length > 0 and math.isclose(length, radius, rel_tol=1e-6), (start, tag)
                        assert abs(dot(tuple(v/length for v in offset), direction)) <= 1e-6, (start, tag)
                records[data[start:index]] += 1
                if collect:
                    entries.append(values)

        fill_snaps, outline_snaps = Counter(), Counter()
        while data[index] == 4:
            self.colors.append(vector(4))
            assert all(0 <= c <= 1 for c in self.colors[-1])
            assert read('Bi') == (0, 4)
            count = len(self.triangles)
            while data[index] != 1:
                normals, triangle = zip(*[(vector(2), vector(3)) for _ in range(3)])
                a, b, c = triangle
                n = cross(sub(b, a), sub(c, a))
                length = math.hypot(*n)
                assert length > 0
                expected = tuple(v/length for v in n)
                assert all(math.dist(expected, normal) < 1e-6 for normal in normals)
                self.triangles.append(triangle)
            expect(b'\x01')
            assert len(self.triangles) > count
            self.groups.append(self.triangles[count:])
            read_snaps(fill_snaps, collect=True)
        expect(b'\x05\x00')
        vector(4)
        if index < len(data) and data[index] in snap_formats:
            read_snaps(outline_snaps)
            assert index == len(data), 'Snap records precede outline primitives'
        while index < len(data):
            assert read('Bi') == (0, 3)
            a, b = vector(3), vector(3)
            assert a != b
            self.lines.append((a, b))
            expect(b'\x01')
            read_snaps(outline_snaps)
        assert index == len(data)
        assert fill_snaps == outline_snaps, 'Snap records differ between passes'
        self.vertices = {v for tri in self.triangles for v in tri}
        actual = tuple(fn(axis) for fn in (min, max) for axis in zip(*self.vertices))
        assert actual == self.bounds, (actual, self.bounds)
        self.sides = Counter((a, b) for tri in self.triangles
                             for a, b in zip(tri, tri[1:] + tri[:1]))
        assert all((a, b) in self.sides or (b, a) in self.sides for a, b in self.lines)
        self.volume = math.fsum(dot(a, cross(b, c)) for a, b, c in self.triangles)/6

    def check_closed(self):
        assert self.volume > 0
        assert all(self.sides[b, a] == n for (a, b), n in self.sides.items())
        assert len({tuple(sorted(line)) for line in self.lines}) == len(self.lines)

    def __str__(self):
        return (f"{self.signature[:9]} | {self.bounds} mm | {len(self.groups)} bodies | "
                f"{len(self.triangles)} triangles | {len(self.lines)} lines | "
                f"signed volume {self.volume:.6f} mm3")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run without -O so assertions check the stream.")
    for filename in sys.argv[1:]:
        print(filename, Osd(filename))
