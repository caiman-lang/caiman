# std/imgprep: grayscale image preprocessing and 64-bit perceptual hashing

Status: current
Area: stdlib
Covers: std/imgprep/caiman.toml, std/imgprep/binarize.cm, std/imgprep/phash.cm, std/imgprep/prep_math.cm, prototype/tests/imgprep_pkg.rs, std/imgprep/dewarp.cm, prototype/tests/imgprep_dewarp.rs, std/ocr_ctc/conv2d_ctc.cm

`std/imgprep/` is a pure-Caiman layer-2 standard package (`package = "imgprep"`, `depends = ["std"]`, `shared = ["std"]`) providing deterministic, zero-steady-state-allocation grayscale image preprocessing and 64-bit 2D-DCT perceptual hashing. All floating-point operations use only IEEE `+`, `-`, `*`, `/`, comparisons, `floor`, `round`, and `sqrt`, with deterministic pure-Caiman sine/cosine in `prep_math.cm`, so the interpreter and the `--emit-c --from-mir` C backend produce bit-identical results.

## 1. Modules and Size Limits

`std/imgprep/caiman.toml` enforces `max_exposed = 200`, `max_fn_lines = 60`, `max_nesting = 4`, `max_params = 6`, and `max_file_lines = 500`.

| File | Role |
|---|---|
| `std/imgprep/caiman.toml` | Package manifest (`layer = 2`, `depends = ["std"]`, `shared = ["std"]`, `exposes = ["*"]`) |
| `std/imgprep/prep_math.cm` | Pure-Caiman deterministic trig (`prep_sin`, `prep_cos`), bilinear sampler/rotator, workspace helpers, insertion sort |
| `std/imgprep/binarize.cm` | `ImgPrepError`, dimension/config types, `img_validate_src`, `img_clahe`, `img_sauvola_binarize`, `img_deskew_median` |
| `std/imgprep/phash.cm` | `img_phash64_dct`, `img_hamming64`, `img_is_duplicate` |

## 2. Types and Error Enum

```
enum ImgPrepError {
    InvalidDims,
    InvalidStride,
    BufferTooShort,
    InvalidParam,
    Overflow,
    WorkspaceTooSmall,
}
```

`impl Error for ImgPrepError { code: "imgprep", retryable: false, personal: false }`

| Type | Fields | Constructor / Default |
|---|---|---|
| `ImgDims` | `w: Int, h: Int, stride: Int` | `img_dims(w, h, stride)` |
| `ClaheConfig` | `tiles_x: Int, tiles_y: Int, clip_limit: Float` | `img_clahe_default()` (`4, 4, 2.0`) |
| `SauvolaConfig` | `radius: Int, k: Float, dyn_range: Float` | `img_sauvola_default()` (`7, 0.2, 128.0`) |
| `DeskewConfig` | `max_angle_deg: Float, step_deg: Float, strips: Int` | `img_deskew_default()` (`15.0, 0.5, 3`) |

## 3. Validation and Overflow Guards

Every entry point validates inputs before touching caller workspaces or output buffers and returns `Err(ImgPrepError)` with zero panics:

1. `w <= 0 || h <= 0` -> `Err(ImgPrepError::InvalidDims)`
2. `stride < w` -> `Err(ImgPrepError::InvalidStride)`
3. `w > MAX_INT / h || stride > MAX_INT / h` -> `Err(ImgPrepError::Overflow)`
4. `img_sauvola_binarize` additionally guards 2D integral squared-sum overflow (`255^2 = 65025` per pixel) before checking buffer length:
   - `w > 141843476153091 / h` (`MAX_INT / 65025`) -> `Err(ImgPrepError::Overflow)`
   - `(w + 1) > (MAX_INT / 2) / (h + 1)` -> `Err(ImgPrepError::Overflow)`
5. `bytes_len(src) == 0 || bytes_len(src) < h * stride` -> `Err(ImgPrepError::BufferTooShort)`
6. Parameter bounds:
   - CLAHE: `1 <= tiles_x <= min(w, 256)`, `1 <= tiles_y <= min(h, 256)`, finite `clip_limit > 0.0` -> else `InvalidParam`
   - Sauvola: `radius >= 1`, finite `0.0 <= k <= 1.0`, finite `dyn_range > 0.0` -> else `InvalidParam`
   - Deskew: finite `0.0 < max_angle_deg <= 45.0`, finite `0.0 < step_deg <= max_angle_deg`, `max_angle_deg / step_deg <= 1000.0`, `1 <= strips <= min(16, h)` -> else `InvalidParam`

## 4. Workspace Contracts (Zero Steady-State Allocations)

Callers pass mutable `out: var Bytes` and `ws: var Vec[Int]` (or `var Vec[Float]`). Input buffers use row `stride` (`src[y * stride + x]`), and output images are written tightly packed (`out[y * w + x]`, length `w * h`). Once workspaces have at least the sizes below, repeated calls perform `0` heap allocations:

| Function | `out` Bytes | `ws` Workspace Size | Return Value |
|---|---|---|---|
| `img_clahe` | `w * h` | `Vec[Int]`: `tiles_x * tiles_y * 256` | `Result[ImgPrepError, Int]` (`w * h`) |
| `img_sauvola_binarize` | `w * h` | `Vec[Int]`: `2 * (w + 1) * (h + 1)` | `Result[ImgPrepError, Int]` (`w * h`) |
| `img_deskew_median` | `w * h` | `Vec[Int]`: `2 * (w + h + 4) + strips` | `Result[ImgPrepError, Float]` (estimated skew angle in degrees) |
| `img_phash64_dct` | — | `Vec[Float]`: `1664` | `Result[ImgPrepError, UInt64]` |
| `img_hamming64` | — | — | `Int` (`0..64`) |
| `img_is_duplicate` | — | — | `Bool` (`max_dist >= 0 && dist <= max_dist`, standard `<= 5`) |

If a workspace is passed empty or smaller on initialization, `prep_ensure_bytes` / `prep_zero_vec_int` / `prep_zero_vec_float` sizes it once; all subsequent calls overwrite in place with zero heap allocations.

## 5. Algorithms

- **`img_clahe`**: Partitions the `w x h` grid into `tiles_x x tiles_y` tiles, builds per-tile 256-bin histograms, clips bins above `max(1, to_int(clip_limit * tile_pixels / 256.0))`, redistributes excess counts uniformly across 256 bins, constructs per-tile CDF lookup tables (`lut[b] = b` on single-bin uniform tiles), and bilinearly interpolates across the four surrounding tile centers for each pixel.
- **`img_sauvola_binarize`**: Builds 2D integral images (`sum` and `sum_sq`) in `ws`, computes local window mean `m` and standard deviation `s = sqrt(max(0.0, E[x^2] - m^2))` over the clamped `(2*radius + 1) x (2*radius + 1)` window, and thresholds against `m * (1.0 + k * (s / dyn_range - 1.0))` writing `255` or `0`.
- **`img_deskew_median`**: Splits `0..h` into `strips` horizontal bands, evaluates candidate angles across `[-max_angle_deg, +max_angle_deg]` in steps of `step_deg` using normalized bin-mean variance (`sum(bin_sum^2 / bin_cnt) - total_sum^2 / total_cnt`, preferring `0.0` on flat/uniform bands), takes the median of active strip angles (in micro-degrees), and rotates `src` by `-angle` around center using bilinear interpolation with border clamping.
- **`img_phash64_dct`**: Downscales `src` to `32 x 32` (area averaging when `w >= 32 && h >= 32`, bilinear sampling otherwise), computes a separable orthonormal `8 x 8` low-frequency 2D-DCT using a `32 x 8` cosine table in `ws`, takes the median of the 63 AC coefficients (excluding DC `[0, 0]`), and packs the comparison bits into `UInt64`.

## 6. Verification

- `caiman-proto test --engine both --sanitize` on `std/imgprep/prep_math.cm`, `std/imgprep/binarize.cm`, and `std/imgprep/phash.cm` with `CAIMAN_LINT=deny` and `ASAN_OPTIONS=detect_leaks=1` (0 failures, 0 engine diffs, 0 sanitizer findings).
- `caiman-proto bench` (`--check-only` and `--source wall --rounds 1`) on `std/imgprep/binarize.cm` and `std/imgprep/phash.cm`.
- `cargo test --test imgprep_pkg` verifies end-to-end interpreter vs `--emit-c --from-mir` bit-identical parity under ASan/UBSan/LSan and `0` steady-state allocations (`allocs(25) == allocs(1)`) via `CAIMAN_STATS=1` and `--stats-json`.

## 7. Rectifying a text strip

`std/imgprep/dewarp.cm` takes dark text on a light, single-channel background. Each entry point below accepts the source buffer, its `ImgDims` and a `DewarpConfig`. The default from `img_dewarp_config_default()` sets `strip_h = 32`, `ink_threshold = 192` and `valley_limit = 0.35`. Ink weight is the positive part of threshold minus intensity.

1. Call `img_detect_merged_rows(src, dims, cfg, ws)` before fitting. It compares horizontal ink in the middle half of the crop with the weaker flanking peak. Each peak must reach at least one fifth of the global maximum. Ties favor the valley closest to the center. When `MergedRowSplit.is_merged` is true, split into rows `[0, split_y)` and `[split_y, h)` and fit each separately. The reported `valley_ratio` is at most the configured limit in this case.
2. Call `img_estimate_strip_baseline(src, dims, cfg, ws)` on a single row. It fits the column ink centroids with a quadratic in `u = x - (w - 1)/2`. Three refits discard residuals above the larger of 0.75 pixels and three times the median absolute residual. Sparse inputs fall back to a line or a constant. Blank images use the geometric center.
3. Call `img_dewarp_strip_bilinear(src, dims, baseline, cfg, out)`. It returns `Result[ImgPrepError, ImgDims]` with packed width `max(1, round(w * strip_h / h))`. For each destination pixel, `img_strip_source_point` maps both axes by `(d + 0.5) * source_size / destination_size - 0.5`. It adds `y0 + a1*u + a2*u*u - (h-1)/2` to the source y coordinate. Sampling clamps borders and rounds once to a byte.

The first two calls reuse a mutable `Vec[Float]` with respectively `2*h` and `2*w` entries. They grow it on demand. Rectification requires an already sized `Bytes` output of at least `packed_width * strip_h` bytes. Short storage returns `BufferTooShort` before any write. The source guards in section 3 apply. Invalid height, threshold outside 1 through 255, valley limit outside [0, 1), or nonfinite curve bounds return `InvalidParam`. Size overflow returns `Overflow`.

### Recognizer input

Use the returned width and height in `OcrShape` from `std/ocr_ctc/conv2d_ctc.cm`. Convert the packed bytes to one row-major `Vec[Float]` plane with the same normalization used for training, for example `1.0 - float(widen(bytes_get(out, i))) / 255.0`. Allocate `ocr_ctc_tape(shape)` and `ocr_ctc_scratch(shape)` once. Keep the scratch bytes private to the recognizer so its zero padding remains intact. The output has one step per pair of input columns. See `docs/spec/STD_MLSEQ.md` for the parameter layout, CTC objective and decoding.

`prototype/tests/imgprep_dewarp.rs` checks the inverse grid to 1e-12, compares pixels with an embedded OpenCV linear remap to one gray level, requires at least 36 dB PSNR against straight synthetic strokes and checks allocation counters and bit parity.
