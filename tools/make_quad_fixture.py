"""Write crates/tlstack-core/tests/data/quad_fixture.json from AstroMosaic's reference code.

Run with the AstroMosaic virtual environment, for example:

    set PYTHONPATH=C:\\Software\\AstroMosaic_v1\\src
    C:\\Software\\AstroMosaic_v1\\.venv\\Scripts\\python.exe tools/make_quad_fixture.py

The fixture pins the Rust ports of ``star_patterns`` (quad codes, local maxima,
quad lists), the catalog's sky-cell scheme and the Poisson log survival
function used by the plate solver.
"""

from __future__ import annotations

import json
from pathlib import Path

import numpy as np
from scipy.stats import poisson

from astromosaic.astrometry import star_catalog
from astromosaic.astrometry.star_patterns import QUAD_BANDS, build_quads, local_maxima, quad_code

OUT = Path(__file__).resolve().parent.parent / "crates/tlstack-core/tests/data/quad_fixture.json"


def unit_vectors_near(rng: np.random.Generator, center: np.ndarray, radius_deg: float, n: int):
    center = center / np.linalg.norm(center)
    helper = np.array([1.0, 0.0, 0.0]) if abs(center[0]) < 0.9 else np.array([0.0, 1.0, 0.0])
    east = np.cross(helper, center)
    east /= np.linalg.norm(east)
    north = np.cross(center, east)
    cos_max = np.cos(np.radians(radius_deg))
    out = []
    for _ in range(n):
        cos_t = rng.uniform(cos_max, 1.0)
        sin_t = np.sqrt(1.0 - cos_t * cos_t)
        phi = rng.uniform(0.0, 2.0 * np.pi)
        v = cos_t * center + sin_t * (np.cos(phi) * east + np.sin(phi) * north)
        out.append(v / np.linalg.norm(v))
    return np.array(out)


def main() -> None:
    rng = np.random.default_rng(7)
    vectors = unit_vectors_near(rng, np.array([0.3, -0.5, 0.81]), 25.0, 60)
    rank = np.arange(len(vectors), dtype=np.intp)
    band = QUAD_BANDS[2]

    maxima = local_maxima(vectors, rank, band.radius)
    pattern = np.arange(len(vectors), dtype=np.intp)
    quads = build_quads(vectors, pattern, band, limit=200)

    codes = []
    for start in range(20):
        members = vectors[start : start + 4]
        result = quad_code(members)
        if result is None:
            codes.append(None)
        else:
            code, order = result
            codes.append({"code": code.tolist(), "order": list(order)})

    positions = [
        (0.0, -90.0), (0.0, 90.0), (359.999, 89.5), (12.5, -45.25), (83.8221, -5.3911),
        (180.0, 0.0), (270.3, 33.3), (45.0, 60.0), (300.1, -60.2), (10.0, 10.0),
        (359.99, -0.01), (1.0, 1.0), (123.456, -78.9), (234.5, 45.5), (89.0, 0.5),
        (200.0, -30.0), (15.0, 75.0), (330.0, -15.0), (60.0, 20.0), (150.0, 85.0),
    ]
    ra = np.array([p[0] for p in positions])
    dec = np.array([p[1] for p in positions])
    cells = star_catalog.cell_index(ra, dec)

    poisson_cases = [(1, 0.5), (8, 0.3), (30, 2.0), (150, 5.0)]
    logsf = [
        {"k": k, "lambda": lam, "logsf": float(poisson.logsf(k - 1, lam))}
        for k, lam in poisson_cases
    ]

    fixture = {
        "vectors": vectors.tolist(),
        "band_index": 2,
        "local_maxima": maxima.tolist(),
        "quads": {
            "limit": 200,
            "stars": quads.stars.tolist(),
            "codes": quads.codes.tolist(),
            "arcs": quads.arcs.tolist(),
        },
        "quad_codes": codes,
        "cell_count": int(star_catalog.CELL_COUNT),
        "cell_index": [
            {"ra": float(r), "dec": float(d), "cell": int(c)} for r, d, c in zip(ra, dec, cells)
        ],
        "poisson_logsf": logsf,
    }
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(fixture, indent=1) + "\n", encoding="utf-8")
    print(f"wrote {OUT}: {len(quads)} quads, {len(maxima)} maxima, {codes.count(None)} None codes")


if __name__ == "__main__":
    main()
