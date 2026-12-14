import struct
import tempfile
import unittest
from pathlib import Path

from read_osd import Osd


POINT = (0.25, 0.125, 0.0, 0.0, 0.0, 1.0)
LINE = (0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0)
ARC = (0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 2.0, 0.0, 0.0, 0.0, 2.0, 0.0)


def record(tag, values):
    return struct.pack(f'<B{len(values)}d', tag, *values)


def fixture(fill=b'', outline=b'', *, contours=True):
    def vector(tag, x, y, z):
        return struct.pack('<B3f', tag, x, y, z)

    color = vector(4, 1, 1, 1)
    a, b, c = vector(3, 0, 0, 0), vector(3, 1, 0, 0), vector(3, 0, 1, 0)
    normal = vector(2, 0, 0, 1)
    header = (b'+SprutCAM: OpenGL stream file (version 2.00)' + bytes(57)
              + struct.pack('<IB6d', 2, 6, 0, 0, 0, 1, 1, 0) + bytes(16)
              + record(7, tuple(float(i % 5 == 0) for i in range(16))))
    triangle = struct.pack('<Bi', 0, 4) + normal + a + normal + b + normal + c + b'\x01'
    edge = struct.pack('<Bi', 0, 3) + a + b + b'\x01' if contours else b''
    return header + b'\x05\x01' + color + triangle + fill + b'\x05\x00' + color + edge + outline


class OsdSnapsTest(unittest.TestCase):
    def parse(self, data):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'fixture.osd'
            path.write_bytes(data)
            return Osd(path)

    def test_records_can_be_reordered_and_repeated(self):
        point, line, arc = record(8, POINT), record(9, LINE), record(10, ARC)
        for contours in (True, False):
            with self.subTest(contours=contours):
                osd = self.parse(fixture(point + arc + line + point, line + point + point + arc,
                                         contours=contours))
                self.assertEqual(osd.snap_points, [POINT, POINT])
                self.assertEqual(osd.snap_lines, [LINE])
                self.assertEqual(osd.snap_arcs, [ARC])
                self.assertEqual(len(osd.lines), int(contours))

    def test_legacy_stream(self):
        osd = self.parse(fixture())
        self.assertEqual((osd.snap_points, osd.snap_lines, osd.snap_arcs), ([], [], []))
        self.assertEqual((len(osd.groups), len(osd.triangles), len(osd.lines)), (1, 1, 1))

    def test_passes_must_match_byte_for_byte_with_multiplicity(self):
        point = record(8, POINT)
        for outline in (point * 2, record(8, (*POINT[:2], -0.0, *POINT[3:]))):
            with self.subTest(outline=outline), self.assertRaisesRegex(AssertionError, 'differ'):
                self.parse(fixture(point, outline))

    def test_invalid_geometry(self):
        invalid = (
            (8, (float('nan'), *POINT[1:])),
            (8, (*POINT[:5], 2.0)),
            (9, (*LINE[:3], *LINE[:3], *LINE[6:])),
            (10, (*ARC[:6], -ARC[6], *ARC[7:])),
            (10, (*ARC[:7], 1.0, *ARC[8:])),
            (10, (*ARC[:7], 0.0, 0.0, 2.0, *ARC[10:])),
        )
        for tag, values in invalid:
            with self.subTest(tag=tag, values=values), self.assertRaises(AssertionError):
                raw = record(tag, values)
                self.parse(fixture(raw, raw))


if __name__ == '__main__':
    unittest.main()
