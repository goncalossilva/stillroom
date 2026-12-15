"""Group unnamed appearances and queue less certain matches for human review."""

from dataclasses import dataclass

import numpy as np

from .inference import Vector

BLOCK = 128
MARGIN = 0.04


@dataclass
class Group:
    members: list[int]
    photos: set[str]
    decisions: set[tuple[str, int]]

    def accepts(self, other: Group) -> bool:
        return self.photos.isdisjoint(other.photos) and not any(
            (decision, 1 - side) in self.decisions for decision, side in other.decisions
        )

    def extend(self, other: Group) -> None:
        self.members.extend(other.members)
        self.photos.update(other.photos)
        self.decisions.update(other.decisions)


def identity_groups(
    vectors: Vector, singles: list[Group], seed_floor: float, support_floor: float
) -> list[Group]:
    """Form strict cores first. Only the original cores can support further joins."""
    groups = seed_groups(vectors, singles, seed_floor)
    groups.sort(key=lambda g: -len(g.members))
    owner = {i: k for k, group in enumerate(groups) for i in group.members}
    best: dict[int, tuple[float, int]] = {}
    runner: dict[int, float] = {}
    for k, core in enumerate(groups):
        if len(core.members) < 2:
            break
        # Two independent photos must support each newcomer, and the core as a
        # whole must agree. Batch the dots so even a large core uses linear space.
        anchors = vectors[core.members]
        support = np.empty(len(vectors), dtype=np.float32)
        for start in range(0, len(vectors), BLOCK):
            scores = np.dot(vectors[start : start + BLOCK], anchors.T)
            mean = scores.mean(axis=1)
            scores.partition(-2, axis=1)
            support[start : start + BLOCK] = np.minimum(mean, scores[:, -2])
        supported = np.flatnonzero(support >= support_floor).tolist()
        candidates = {owner[i] for i in supported if i in owner}
        for j in candidates:
            if j <= k or not core.accepts(groups[j]):
                continue
            strength = float(support[groups[j].members].min())
            if strength < support_floor:
                continue
            previous = best.get(j)
            if previous is None or strength > previous[0]:
                best[j] = strength, k
                if previous is not None:
                    runner[j] = previous[0]
            else:
                runner[j] = max(runner.get(j, 0), strength)

    # A tie in either direction is ambiguous: one face fits two cores, or two
    # people in one photo fit the same core. Don't decide by region id.
    taken = set()
    seen: dict[tuple[int, str], tuple[float, int]] = {}
    ambiguous = set()
    order = sorted(best, key=lambda i: (best[i][1], -best[i][0], i))
    for j in order:
        strength, k = best[j]
        for photo in groups[j].photos:
            top, other = seen.setdefault((k, photo), (strength, j))
            if other != j:
                ambiguous.add(j)
                if top - strength < MARGIN:
                    ambiguous.add(other)
    for j in order:
        strength, k = best[j]
        if k in taken or j in ambiguous or strength - runner.get(j, 0) < MARGIN:
            continue
        if groups[k].accepts(groups[j]):
            groups[k].extend(groups[j])
            taken.add(j)
    return [group for k, group in enumerate(groups) if k not in taken]


def seed_groups(vectors: Vector, singles: list[Group], floor: float) -> list[Group]:
    """Every pair in a seed must match, even if they have a common neighbor."""
    remaining = np.ones(len(singles), dtype=bool)
    indices = np.array([group.members[0] for group in singles], dtype=np.intp)
    seeds: list[Group] = []
    for start in range(0, len(singles), BLOCK):
        batch = start + np.flatnonzero(remaining[start : start + BLOCK])
        scores = np.dot(vectors[indices[batch]], vectors[indices[start:]].T)
        for seed, row in zip(batch.tolist(), scores, strict=True):
            if not remaining[seed]:
                continue
            group = singles[seed]
            seeds.append(group)
            remaining[seed] = False
            choices = start + np.flatnonzero(remaining[start:] & (row >= floor))
            order = np.argsort(-row[choices - start], kind="stable")
            for i in choices[order].tolist():
                if not group.accepts(singles[i]):
                    continue
                if len(group.members) > 1 and not np.all(
                    np.dot(vectors[group.members[1:]], vectors[indices[i]]) >= floor
                ):
                    continue
                group.extend(singles[i])
                remaining[i] = False
    return seeds


def possible_merges(
    vectors: Vector, groups: list[Group], floor: float
) -> list[tuple[float, Group, Group]]:
    """Rank each group's best compatible neighbor by similarity of mean portraits."""
    if len(groups) < 2:
        return []
    centers = np.stack([vectors[g.members].mean(axis=0) for g in groups])
    centers /= np.maximum(np.linalg.norm(centers, axis=1, keepdims=True), 1e-8)
    choices: dict[tuple[int, int], float] = {}
    for start in range(0, len(groups), BLOCK):
        scores = np.dot(centers[start : start + BLOCK], centers.T)
        for i, row in enumerate(scores, start):
            row[i] = -1
            candidates = np.flatnonzero(row >= floor)
            for j in candidates[np.argsort(-row[candidates], kind="stable")].tolist():
                if groups[i].accepts(groups[j]):
                    choices[min(i, j), max(i, j)] = (float(row[j]) - floor) / (1 - floor)
                    break
    # Keep one recommendation per subject. Review can change either group's members.
    pairs = []
    seen: set[int] = set()
    for i, j in sorted(choices, key=lambda key: -choices[key]):
        if i not in seen and j not in seen:
            pairs.append((choices[i, j], groups[i], groups[j]))
            seen.update((i, j))
    return pairs
