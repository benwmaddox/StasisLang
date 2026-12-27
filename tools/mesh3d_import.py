"""Bake a static, opaque glTF 2.0 scene or local mesh into a Stasis mesh builder.

Only POSITION and material baseColorFactor affect the flat-colored output.
The renderer derives geometric face normals. No runtime importer is needed.
"""

import argparse
import base64
import json
import math
import re
from pathlib import Path
import struct
from urllib.parse import unquote

MAX_BYTES = 16 * 1024 * 1024
MAX_TRIANGLES = 65535 // 3
CHUNK_SIZE = 64
IDENTITY = (1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1)


def require(ok, message):
    if not ok:
        raise ValueError(message)


def item(seq, index):
    require(isinstance(seq, list) and type(index) is int and 0 <= index < len(seq),
            f"invalid glTF index {index!r}")
    return seq[index]


def read_file(path):
    with path.open("rb") as src:
        data = src.read(MAX_BYTES + 1)
    require(len(data) <= MAX_BYTES, "file exceeds 16 MiB")
    return data


def load(path):
    raw = read_file(path)
    binary = None
    if raw.startswith(b"glTF"):
        require(len(raw) >= 20 and struct.unpack_from("<II", raw, 4) == (2, len(raw)),
                "invalid GLB header")
        offset = 12
        chunks = {}
        while offset < len(raw):
            require(offset + 8 <= len(raw), "truncated GLB chunk")
            length, kind = struct.unpack_from("<I4s", raw, offset)
            offset += 8
            require(length % 4 == 0 and offset + length <= len(raw), "invalid GLB chunk")
            require(chunks or kind == b"JSON", "missing GLB JSON")
            require(kind not in chunks, "duplicate GLB chunk")
            chunks[kind] = raw[offset:offset + length]
            offset += length
        require(b"JSON" in chunks, "missing GLB JSON")
        raw = chunks[b"JSON"]
        binary = chunks.get(b"BIN\x00")
    doc = json.loads(raw)
    require(doc["asset"]["version"] == "2.0", "expected glTF 2.0")
    require(not doc.get("extensionsRequired"), "required extensions unsupported")
    buffers = []
    total = 0
    for index, desc in enumerate(doc["buffers"]):
        uri = desc.get("uri")
        if uri is None:
            require(index == 0 and binary is not None, "missing GLB binary")
            data = binary
        elif uri.startswith("data:"):
            header, payload = uri.split(",", 1)
            require(header.endswith(";base64"), "expected base64 data URI")
            data = base64.b64decode(payload, validate=True)
        else:
            name = unquote(uri)
            require(name and ":" not in name and not name.startswith(("/", "\\")),
                    "expected a relative buffer path")
            source = (path.parent / name).resolve()
            require(source.is_relative_to(path.parent.resolve()), "buffer outside model directory")
            data = read_file(source)
        total += len(data)
        require(total <= MAX_BYTES, "buffers exceed 16 MiB")
        require(type(desc["byteLength"]) is int and 0 < desc["byteLength"] <= len(data),
                "invalid or truncated buffer")
        buffers.append(data[:desc["byteLength"]])
    return doc, buffers


def accessor(doc, buffers, index, positions):
    a = item(doc["accessors"], index)
    require("sparse" not in a and not a.get("normalized"), "unsupported accessor")
    formats = {5126: "fff"} if positions else {5121: "B", 5123: "H", 5125: "I"}
    require(a["type"] == ("VEC3" if positions else "SCALAR")
            and a["componentType"] in formats, "invalid position or index format")
    fmt = struct.Struct("<" + formats[a["componentType"]])
    view = item(doc["bufferViews"], a["bufferView"])
    data = item(buffers, view["buffer"])
    start = view.get("byteOffset", 0)
    end = start + view["byteLength"]
    first = start + a.get("byteOffset", 0)
    stride = view.get("byteStride", fmt.size)
    count = a["count"]
    require(all(type(n) is int for n in (start, first, end, stride, count)), "invalid byte range")
    require(0 < count <= 3 * MAX_TRIANGLES and fmt.size <= stride <= 252
            and 0 <= start <= first and first + (count - 1) * stride + fmt.size <= end <= len(data),
            "accessor exceeds view or size limit")
    return [fmt.unpack_from(data, first + n * stride) for n in range(count)]


def local_matrix(node):
    if "matrix" in node:
        require(len(node["matrix"]) == 16 and node["matrix"][3::4] == [0, 0, 0, 1]
                and not any(k in node for k in ("scale", "rotation", "translation")),
                "expected one affine matrix or translation, rotation and scale")
        return node["matrix"]
    x, y, z, w = node.get("rotation", (0, 0, 0, 1))
    require(math.isclose(x*x + y*y + z*z + w*w, 1.0, abs_tol=1e-4), "invalid rotation")
    a, b, c = node.get("scale", (1, 1, 1))
    tx, ty, tz = node.get("translation", (0, 0, 0))
    return (
        a*(1-2*(y*y+z*z)), a*2*(x*y+z*w), a*2*(x*z-y*w), 0,
        b*2*(x*y-z*w), b*(1-2*(x*x+z*z)), b*2*(y*z+x*w), 0,
        c*2*(x*z+y*w), c*2*(y*z-x*w), c*(1-2*(x*x+y*y)), 0,
        tx, ty, tz, 1,
    )


def transform(m, v):
    return tuple(sum(m[r + 4*k] * v[k] for k in range(4)) for r in range(4))


def literal(value):
    require(math.isfinite(value) and abs(value) <= 1_000_000, "invalid coordinate")
    result = f"{value:.12f}".rstrip("0")
    return result + "0" if result.endswith(".") else result


def mirrored(m):
    # A reflection reverses the authored front face. Undo it for backface culling.
    det = (m[0] * (m[5]*m[10] - m[6]*m[9])
           - m[4] * (m[1]*m[10] - m[2]*m[9])
           + m[8] * (m[1]*m[6] - m[2]*m[5]))
    require(math.isfinite(det) and det != 0, "singular or nonfinite model transform")
    return det < 0


def flat_color(doc, primitive):
    mat = item(doc["materials"], primitive["material"]) if "material" in primitive else {}
    pbr = mat.get("pbrMetallicRoughness", {})
    require(not mat.get("doubleSided"), "double-sided materials unsupported")
    require(not any(k.endswith("Texture") for obj in (mat, pbr) for k in obj)
            and mat.get("alphaMode", "OPAQUE") == "OPAQUE" and not mat.get("extensions")
            and mat.get("emissiveFactor", [0, 0, 0]) == [0, 0, 0],
            "only opaque, untextured base colors are supported")
    rgba = pbr.get("baseColorFactor", [1, 1, 1, 1])
    require(len(rgba) == 4 and all(type(x) in (float, int) and 0 <= x <= 1 for x in rgba),
            "invalid RGBA baseColorFactor")
    return rgba[:3]


def read_triangles(doc, buffers, mesh_index):
    triangles = []

    def add_mesh(index, world):
        mesh = item(doc["meshes"], index)
        flip = mirrored(world)
        require(mesh["primitives"], "empty mesh")
        for primitive in mesh["primitives"]:
            attrs = primitive["attributes"]
            require(primitive.get("mode", 4) == 4 and "targets" not in primitive
                    and not primitive.get("extensions"), "expected uncompressed static triangles")
            require("POSITION" in attrs and not any(k.startswith(("COLOR_", "JOINTS_", "WEIGHTS_"))
                                                   for k in attrs),
                    "expected POSITION without vertex colors or skinning")
            rgb = flat_color(doc, primitive)
            vertices = accessor(doc, buffers, attrs["POSITION"], True)
            indices = ([i for i, in accessor(doc, buffers, primitive["indices"], False)]
                       if "indices" in primitive else range(len(vertices)))
            require(len(indices) % 3 == 0, "incomplete triangle")
            require(len(triangles) + len(indices) // 3 <= MAX_TRIANGLES,
                    f"exceeds {MAX_TRIANGLES} triangles, split the mesh")
            for i in range(0, len(indices), 3):
                a, b, c = indices[i:i+3]
                order = (a, c, b) if flip else (a, b, c)
                points = [transform(world, (*item(vertices, j), 1)) for j in order]
                triangles.append([v for p in points for v in p[:3]] + rgb)

    visited = set()

    def visit(index, parent, depth):
        node = item(doc["nodes"], index)
        require(index not in visited and depth < 64 and len(visited) < 4096, "invalid scene tree")
        visited.add(index)
        require("skin" not in node and not node.get("extensions"), "unsupported node skin or extension")
        local = local_matrix(node)
        world = tuple(x for i in range(0, 16, 4) for x in transform(parent, local[i:i+4]))
        if "mesh" in node:
            add_mesh(node["mesh"], world)
        for child in node.get("children", []):
            visit(child, world, depth + 1)

    if mesh_index is not None:
        add_mesh(mesh_index, IDENTITY)
    elif doc.get("scenes"):
        require(not doc.get("animations"), "animated scenes unsupported, select a static --mesh")
        scene = item(doc["scenes"], doc.get("scene", 0))
        for root in scene.get("nodes", []):
            visit(root, IDENTITY, 0)
    else:
        require(len(doc["meshes"]) == 1 and not doc.get("nodes"),
                "no default scene, select a local mesh with --mesh INDEX")
        add_mesh(0, IDENTITY)
    require(triangles, "empty scene")
    return triangles


def convert(path, mesh_index=None, name="model"):
    require(re.fullmatch("[a-z][a-z0-9_]*", name), "expected a lowercase name such as train_car")
    doc, buffers = load(path)
    triangles = read_triangles(doc, buffers, mesh_index)
    signature = f"(builder: Scene3D<{len(triangles)}, 1, 1>, model: Mesh3D): bool"
    lines = ['import "/.stasis_cache/toolchain/src/stdlib/graphics3d.stasis";', ""]
    parts = []
    for i in range(0, len(triangles), CHUNK_SIZE):
        part = f"build_{name}_part_{len(parts)}"
        parts.append(part)
        lines.append(f"function {part}{signature} {{")
        for triangle in triangles[i:i+CHUNK_SIZE]:
            args = ", ".join(map(literal, triangle))
            lines.extend([f"    if (!builder.triangle(model, {args})) {{", "        return false;", "    }"])
        lines.extend(["    return true;", "}", ""])
    lines.extend([f"function build_{name}{signature} {{", "    builder.clear_meshes();",
                  "    builder.start_mesh(model);"])
    for part in parts:
        lines.extend([f"    if (!{part}(builder, model)) {{", "        return false;", "    }"])
    lines.extend(["    return true;", "}", ""])
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("model", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--mesh", type=int, help="extract one zero-based mesh in local coordinates")
    parser.add_argument("--name", default="model", help="function suffix, default model")
    args = parser.parse_args()
    try:
        require(args.output.suffix == ".stasis", "output must be a .stasis file")
        require(args.model.resolve() != args.output.resolve(), "input and output must be distinct")
        source = convert(args.model, args.mesh, args.name)
        args.output.write_text(source, encoding="ascii", newline="\n")
        print(source.rsplit("\nfunction ", 1)[-1].split(" {", 1)[0])
    except (OSError, ValueError, TypeError, AttributeError, KeyError, struct.error, OverflowError) as err:
        parser.error(f"cannot import {args.model}: {err}")


if __name__ == "__main__":
    main()
