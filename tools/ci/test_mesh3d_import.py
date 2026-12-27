"""Tests for the offline, flat-color Stasis geometry importer."""

import base64
import json
import struct
import tempfile
import unittest
from pathlib import Path

from tools.mesh3d_import import CHUNK_SIZE, MAX_TRIANGLES, convert


class MeshImportTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.path = Path(temp.name) / "asset.gltf"
        self.positions = struct.pack("<9f", 0, 0, 0, 1, 0, 0, 0, 1, 0)
        self.primitive = {"attributes": {"POSITION": 0}, "indices": 1, "material": 0}
        self.node = {"mesh": 0}
        self.pbr = {"baseColorFactor": [0.125, 0.5, 1, 1]}
        self.doc = {
            "asset": {"version": "2.0"},
            "scenes": [{"nodes": [0]}],
            "nodes": [self.node],
            "meshes": [{"primitives": [self.primitive]}],
            "materials": [{"pbrMetallicRoughness": self.pbr}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"},
                {"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR"},
            ],
        }
        self.set_data(self.positions, struct.pack("<3H", 1, 2, 0))

    def set_data(self, vertices, indices=b""):
        self.data = vertices + indices
        self.doc["buffers"] = [{
            "uri": "data:application/octet-stream;base64," + base64.b64encode(self.data).decode(),
            "byteLength": len(self.data),
        }]
        self.doc["bufferViews"] = [
            {"buffer": 0, "byteLength": len(vertices)},
            {"buffer": 0, "byteLength": len(indices), "byteOffset": len(vertices)},
        ]

    def render(self, **kwargs):
        self.path.write_text(json.dumps(self.doc), encoding="utf-8")
        return convert(self.path, **kwargs)

    def test_unsigned_index_widths_and_color(self):
        for kind, fmt in [(5121, "B"), (5123, "H"), (5125, "I")]:
            with self.subTest(component=kind):
                self.set_data(self.positions, struct.pack("<3" + fmt, 1, 2, 0))
                self.doc["accessors"][1]["componentType"] = kind
                self.assertIn("builder.triangle(model, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, "
                              "0.0, 0.0, 0.0, 0.125, 0.5, 1.0)", self.render())

    def test_padded_glb_is_identical_to_embedded_gltf(self):
        expected = self.render()
        del self.doc["buffers"][0]["uri"]
        doc = json.dumps(self.doc).encode()
        doc += b" " * (-len(doc) % 4)
        binary = self.data + b"\x00" * (-len(self.data) % 4)
        chunks = (struct.pack("<I4s", len(doc), b"JSON") + doc
                  + struct.pack("<I4s", len(binary), b"BIN\x00") + binary)
        model = self.path.with_suffix(".glb")
        model.write_bytes(struct.pack("<4sII", b"glTF", 2, 12 + len(chunks)) + chunks)
        self.assertEqual(convert(model), expected)
        model.write_bytes(model.read_bytes()[:-1])
        with self.assertRaisesRegex(ValueError, "GLB header"):
            convert(model)

    def test_external_interleaved_unindexed_positions(self):
        self.set_data(struct.pack("<12f", 0, 0, 0, 9, 1, 0, 0, 9, 0, 1, 0, 9))
        self.doc["buffers"][0]["uri"] = "model%20data.bin"
        (self.path.parent / "model data.bin").write_bytes(self.data)
        self.doc["bufferViews"][0]["byteStride"] = 16
        del self.primitive["indices"]
        self.assertIn("builder.triangle(model, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, "
                      "0.0, 1.0, 0.0,", self.render())

    def test_reflected_hierarchy_and_local_selection(self):
        self.doc["nodes"] = [{"translation": [3, 0, 0], "children": [1]}, self.node]
        self.node["scale"] = [-1, 1, 1]
        self.assertIn("builder.triangle(model, 2.0, 0.0, 0.0, 3.0, 0.0, 0.0, "
                      "3.0, 1.0, 0.0,", self.render())
        local = self.render(mesh_index=0, name="wagon")
        self.assertIn("builder.triangle(model, 1.0, 0.0, 0.0,", local)
        self.assertIn("function build_wagon(builder: Scene3D<1, 1, 1>", local)
        with self.assertRaisesRegex(ValueError, "index"):
            self.render(mesh_index=-1)
        with self.assertRaisesRegex(ValueError, "name"):
            self.render(name="bad(name")

    def test_chunked_functions_and_capacity(self):
        count = CHUNK_SIZE + 1
        self.set_data(self.positions, struct.pack("<3H", 0, 1, 2) * count)
        self.doc["accessors"][1]["count"] = 3 * count
        source = self.render()
        self.assertEqual(source.count("builder.triangle("), count)
        self.assertEqual(source.count("function build_model_part_"), 2)
        self.assertIn(f"Scene3D<{count}, 1, 1>", source)
        self.assertEqual(source.count("builder.clear_meshes();"), 1)
        self.doc["accessors"][1]["count"] = 3 * (MAX_TRIANGLES + 1)
        with self.assertRaisesRegex(ValueError, "size limit"):
            self.render()

    def test_path_bounds_and_malformed_geometry(self):
        for uri in ("../other.bin", "%2e%2e/other.bin", "https://example.com/data.bin", "/data.bin"):
            with self.subTest(uri=uri), self.assertRaisesRegex(ValueError, "path|outside"):
                self.doc["buffers"][0]["uri"] = uri
                self.render()
        self.set_data(self.positions, struct.pack("<3H", 0, 1, 3))
        with self.assertRaisesRegex(ValueError, "index"):
            self.render()
        self.doc["bufferViews"][0]["byteLength"] = 35
        with self.assertRaisesRegex(ValueError, "exceeds view"):
            self.render()

    def test_unsupported_rendering_features_fail_explicitly(self):
        for target, field, value, reason in [
            (self.primitive, "mode", 5, "triangles"),
            (self.primitive, "targets", [{}], "triangles"),
            (self.node, "skin", 0, "skin"),
            (self.doc, "animations", [{}], "animated"),
            (self.primitive["attributes"], "COLOR_0", 2, "vertex colors"),
            (self.pbr, "baseColorTexture", {"index": 0}, "untextured"),
            (self.doc["materials"][0], "alphaMode", "BLEND", "opaque"),
            (self.doc["materials"][0], "doubleSided", True, "double-sided"),
            (self.doc["accessors"][0], "sparse", {}, "accessor"),
            (self.node, "children", [0], "scene tree"),
            (self.node, "translation", [float("inf"), 0, 0], "coordinate"),
        ]:
            target[field] = value
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, reason):
                self.render()
            del target[field]


if __name__ == "__main__":
    unittest.main()
