"""Conservative grouping of unnamed subjects from stored identity vectors."""

from collections.abc import Iterator

import numpy as np

from .inference import Vector

SEED_BLOCK = 128


def identity_groups(vectors: Vector, photos: list[str], floor: float) -> Iterator[list[int]]:
    """Greedy complete-link groups, in the caller's stable region order."""
    with np.errstate(over="ignore", invalid="ignore"):
        norms = np.sqrt(np.einsum("ij,ij->i", vectors, vectors))
    unassigned = np.isfinite(norms) & (norms > 1e-8)
    vectors[~unassigned] = 0
    vectors /= np.where(unassigned, norms, 1)[:, None]

    # Batch comparisons in BLAS without retaining an N-by-N score matrix. Work
    # is quadratic in the worst case; scratch space beyond the vectors is O(N).
    for start in range(0, len(photos) - 1, SEED_BLOCK):
        seeds = start + np.flatnonzero(unassigned[start : start + SEED_BLOCK])
        if not seeds.size:
            continue
        scores = np.dot(vectors[seeds], vectors[start:].T)
        for seed, row in zip(seeds.tolist(), scores, strict=True):
            if not unassigned[seed]:
                continue
            after = seed + 1
            choices = after + np.flatnonzero(unassigned[after:] & (row[after - start :] >= floor))
            if not choices.size:
                continue
            order = np.argsort(-row[choices - start], kind="stable")
            members = [seed]
            seen = {photos[seed]}
            peers = np.empty((len(choices), vectors.shape[1]), dtype=vectors.dtype)
            for i in choices[order].tolist():
                if photos[i] in seen:
                    continue
                count = len(members) - 1
                if count and not np.all(np.dot(peers[:count], vectors[i]) >= floor):
                    continue
                # The seed matched already; every other member must match too.
                peers[count] = vectors[i]
                members.append(i)
                seen.add(photos[i])
                unassigned[i] = False
            if len(members) > 1:
                yield members
