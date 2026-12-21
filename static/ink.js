let played = false;
// Always clean up an interrupted switch, even when the ink has already played.
export function refreshFramePictures(gallery, preview) {
    const reduced = matchMedia('(prefers-reduced-motion: reduce)');
    const panels = [];
    for (const pair of gallery.querySelectorAll('.frame-pair')) {
        const control = pair.closest('article')?.querySelector('[data-action="frame-show"]');
        const show = control instanceof HTMLButtonElement ? control : null;
        pair.querySelector('canvas')?.remove();
        if (show)
            show.disabled = false;
        if (played || reduced.matches || document.hidden)
            continue;
        const [current, next] = pair.children;
        const from = (preview ? current : next)?.querySelector('.frame-picture');
        const to = (preview ? next : current)?.querySelector('.frame-picture');
        if (!from || !to)
            continue;
        const before = from.getBoundingClientRect();
        const after = to.getBoundingClientRect();
        // A previous delivery may have used a different panel or orientation.
        if (before.width !== after.width ||
            before.height !== after.height ||
            after.bottom <= 0 ||
            after.top >= innerHeight)
            continue;
        const source = from.querySelector('img'), target = to.querySelector('img');
        if ((source && !source.naturalWidth) || (target && !target.naturalWidth))
            continue;
        try {
            const { canvas, paint } = inkPanel(source, target, after);
            to.append(canvas);
            panels.push({ canvas, paint, show });
            if (preview && show)
                show.disabled = true;
        }
        catch {
            // Canvas readback can be unavailable. The destination is already visible.
        }
    }
    const first = panels[0];
    if (!first)
        return;
    // Count the whole gallery once, and only if a panel can actually animate.
    played = true;
    const start = performance.now();
    const update = (now) => {
        if (!first.canvas.isConnected)
            return;
        const elapsed = Math.max(0, now - start);
        if (elapsed < 2000 && !reduced.matches && !document.hidden) {
            for (const panel of panels)
                panel.paint(elapsed);
            requestAnimationFrame(update);
        }
        else {
            for (const { canvas, show } of panels) {
                canvas.remove();
                if (show)
                    show.disabled = false;
            }
        }
    };
    update(start);
}
function inkPanel(from, to, bounds) {
    const canvas = document.createElement('canvas');
    const scale = Math.min(2, 384 / Math.max(bounds.width, bounds.height));
    const w = (canvas.width = Math.round(bounds.width * scale));
    const h = (canvas.height = Math.round(bounds.height * scale));
    const ctx = canvas.getContext('2d', { alpha: false, willReadFrequently: true });
    if (!ctx)
        throw new Error('Canvas rendering is unavailable.');
    const pixels = (img) => {
        if (img?.classList.contains('cropped-picture')) {
            // Use the same normalized crop that CSS laid out, including Smart Enhance.
            const rect = img.getBoundingClientRect();
            ctx.drawImage(img, ((rect.left - bounds.left) * w) / bounds.width, ((rect.top - bounds.top) * h) / bounds.height, (rect.width * w) / bounds.width, (rect.height * h) / bounds.height);
        }
        else {
            // A new frame may have neither a confirmed display nor a snapshot yet.
            ctx.fillStyle = '#fcfbf6';
            ctx.fillRect(0, 0, w, h);
            if (img) {
                const fit = Math.min(w / img.naturalWidth, h / img.naturalHeight);
                const width = img.naturalWidth * fit, height = img.naturalHeight * fit;
                ctx.drawImage(img, (w - width) / 2, (h - height) / 2, width, height);
            }
        }
        return ctx.getImageData(0, 0, w, h).data;
    };
    const passes = inkPasses(pixels(from), pixels(to));
    const output = ctx.createImageData(w, h);
    canvas.setAttribute('aria-hidden', 'true');
    const paint = (elapsed) => {
        const index = passes.findIndex(([time]) => time > elapsed);
        const before = passes[index - 1], after = passes[index];
        if (!before || !after)
            return;
        const [start, a] = before, [end, b] = after;
        const t = (elapsed - start) / (end - start);
        const mix = t * t * (3 - 2 * t);
        for (let i = 0; i < a.length; i++) {
            const channel = a[i] ?? 0;
            output.data[i] = channel + ((b[i] ?? 0) - channel) * mix;
        }
        ctx.putImageData(output, 0, 0);
    };
    return { canvas, paint };
}
// A whole-panel refresh: erase the previous picture, then let warm and cool
// pigments develop at different rates. Build the short-lived plates once.
function inkPasses(from, to) {
    const plate = () => new Uint8ClampedArray(from.length).fill(255);
    const wash = plate(), paper = plate(), cobalt = plate(), indigo = plate(), midnight = plate();
    const dark = plate(), red = plate(), ember = plate(), sepia = plate(), saffron = plate();
    const milk = plate(), split = plate(), steel = plate(), proof = plate(), dry = plate();
    const clamp = (x) => Math.min(1, Math.max(0, x));
    const light = (r, g, b) => (0.24 * r + 0.64 * g + 0.12 * b) / 255;
    let i;
    function color(layer, r, g, b, grain) {
        layer[i] = r + grain;
        layer[i + 1] = g + grain;
        layer[i + 2] = b + grain;
    }
    for (i = 0; i < from.length; i += 4) {
        const grain = 11 * (Math.random() - 0.5) + 9 * (Math.random() - 0.5);
        const old = clamp(light(from[i] ?? 0, from[i + 1] ?? 0, from[i + 2] ?? 0) * 1.35 - 0.13);
        const trace = (0.47 - old) * 9;
        color(wash, 166 + 29 * old, 158 + 25 * old, 100 + 25 * old, grain);
        color(paper, 179, 178, 114, grain + trace);
        color(cobalt, 57, 87, 145, grain + trace);
        color(indigo, 43, 51, 82, grain * 0.7 + trace);
        color(midnight, 29, 29, 46, grain * 0.4 + trace * 0.7);
        color(dark, 35, 22, 25, grain * 0.35 + trace * 0.4);
        color(red, 66, 30, 30, grain * 0.5 + trace * 0.3);
        const r = to[i] ?? 0, g = to[i + 1] ?? 0, b = to[i + 2] ?? 0;
        const luma = light(r, g, b), tone = clamp(luma * 1.35 - 0.13);
        const warm = clamp((r - b) * 0.006 + 0.16), blue = clamp((b - r) * 0.009 + 0.24);
        const key = clamp((luma - 0.23) * 2.65 + 0.25 * warm + grain * 0.005);
        const cool = clamp(blue * 1.05 + tone * 0.57 - warm * 0.4);
        const cyan = clamp((cool - 0.39) * 2.3 + grain * 0.009);
        color(ember, 51 + 68 * key + warm * 24, 23 + 24 * key, 24 + 9 * key, grain * 0.55);
        color(sepia, 64 + 114 * tone + warm * 22, 34 + 93 * tone, 33 + 28 * tone, grain * 1.6);
        color(saffron, 69 + 134 * key, 40 + 132 * key, 35 + 34 * key, grain * 1.6);
        color(milk, 128 + 66 * key - 69 * cool, 100 + 69 * key - 34 * cool, 52 + 85 * cool, grain * 1.6);
        color(split, 133 + 48 * key - (96 + 21 * key) * cyan, 116 + 47 * key - (50 + 25 * key) * cyan, 64 + 78 * cyan, grain * 1.6);
        color(steel, 47 + 0.4 * r + 25 * warm - 22 * cyan, 54 + 0.39 * g + 24 * warm - 10 * cyan, 73 + 0.37 * b + 26 * cyan, grain);
        color(proof, 35 + 0.71 * r + 14 * warm - 15 * blue, 33 + 0.73 * g, 34 + 0.7 * b + 19 * blue - 19 * warm, grain);
        color(dry, 28 + 0.8 * r - 8 * tone, 25 + 0.81 * g - 6 * tone, 24 + 0.79 * b - 5 * tone, grain);
    }
    // Milliseconds. Hold the intermediate tones instead of flashing back and
    // forth between the brightest and darkest plates on light photos.
    return [
        [0, from],
        [70, wash],
        [110, paper],
        [150, cobalt],
        [190, indigo],
        [240, midnight],
        [300, dark],
        [330, red],
        [370, dark],
        [440, red],
        [470, dark],
        [560, red],
        [590, dark],
        [620, dark],
        [670, ember],
        [740, sepia],
        [800, saffron],
        [900, milk],
        [970, milk],
        [1020, split],
        [1060, milk],
        [1120, milk],
        [1180, split],
        [1260, split],
        [1320, steel],
        [1450, proof],
        [1580, proof],
        [1680, dry],
        [1950, dry],
        [2000, to],
    ];
}
