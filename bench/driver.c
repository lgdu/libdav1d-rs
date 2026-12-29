// SPDX-License-Identifier: BSD-2-Clause
// Build this exact driver against either implementation of the dav1d 7 ABI.
#define _POSIX_C_SOURCE 200809L
#include <dav1d/dav1d.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#if DAV1D_API_VERSION_MAJOR != 7
#error "Use the dav1d 7 headers for both builds"
#endif

static uint64_t now_ns(clockid_t clock) {
    struct timespec t;
    if (clock_gettime(clock, &t)) {
        perror("clock_gettime");
        exit(1);
    }
    return (uint64_t)t.tv_sec * 1000000000 + t.tv_nsec;
}

// Unlike getrusage(RUSAGE_SELF), VmHWM excludes the launcher before exec().
static size_t peak_kib(void) {
    FILE *f = fopen("/proc/self/status", "r");
    if (!f) return 0;
    char line[256];
    size_t peak = 0;
    while (fgets(line, sizeof(line), f))
        if (sscanf(line, "VmHWM: %zu kB", &peak) == 1) break;
    fclose(f);
    return peak;
}

static int parse_limit(const char *s, int max) {
    char *end;
    long n = strtol(s, &end, 10);
    if (end == s || *end || n < 0 || n > max) {
        fprintf(stderr, "Expected 0..%d, got '%s'\n", max, s);
        exit(2);
    }
    return (int)n;
}

static uint32_t le32(const uint8_t *p) {
    return p[0] | (p[1] << 8) | (p[2] << 16) | ((uint32_t)p[3] << 24);
}

// Only visible samples, no alignment padding. For 10/12 bpc use native u16.
static int write_picture(const Dav1dPicture *pic) {
    const Dav1dPictureParameters p = pic->p;
    const int planes = p.layout == DAV1D_PIXEL_LAYOUT_I400 ? 1 : 3;
    for (int plane = 0; plane < planes; plane++) {
        int sx = plane && p.layout != DAV1D_PIXEL_LAYOUT_I444;
        int sy = plane && p.layout == DAV1D_PIXEL_LAYOUT_I420;
        size_t width = (size_t)((p.w + sx) >> sx) * (p.bpc > 8 ? 2 : 1);
        int height = (p.h + sy) >> sy;
        const uint8_t *data = pic->data[plane];
        for (int y = 0; y < height; y++) {
            const uint8_t *row = data + y * pic->stride[plane != 0];
            if (fwrite(row, 1, width, stdout) != width) return -1;
        }
    }
    return 0;
}

#ifdef RESOLUTION_TIMING
// One stream per driver process. Measure intervals between displayed
// pictures. An interval may include hidden pictures and packet reads.
static struct {
    int width, height;
    uint64_t previous, first_ns, changes, change_ns, steady_ns;
} timing;

static void record_picture(int w, int h) {
    uint64_t now = now_ns(CLOCK_MONOTONIC);
    uint64_t interval = now - timing.previous;
    if (!timing.width) {
        timing.first_ns = interval;
    } else if (w != timing.width || h != timing.height) {
        timing.changes++;
        timing.change_ns += interval;
    } else {
        timing.steady_ns += interval;
    }
    timing.width = w;
    timing.height = h;
    timing.previous = now;
}
#endif

// 1: produced a picture, 0: needs input (or done at EOF), -1: error.
static int receive(Dav1dContext *ctx, int raw, uint64_t *frames) {
    Dav1dPicture pic = {0};
    int got = dav1d_get_picture(ctx, &pic);
    if (got == DAV1D_ERR(EAGAIN)) return 0;
    if (got < 0) {
        fprintf(stderr, "dav1d_get_picture: %d\n", got);
        return -1;
    }
    int failed = raw && write_picture(&pic);
#ifdef RESOLUTION_TIMING
    if (!raw) record_picture(pic.p.w, pic.p.h);
#endif
    dav1d_picture_unref(&pic);
    if (failed) return -1;
    (*frames)++;
    return 1;
}

static int decode(Dav1dContext *ctx, FILE *f, int raw, uint64_t *frames) {
    uint8_t h[32];
    if (fread(h, 1, sizeof(h), f) != sizeof(h) ||
        memcmp(h, "DKIF\0\0\x20\0AV01", 12) != 0) {
        fprintf(stderr, "Expected AV1 in a standard 32-byte IVF header\n");
        return -1;
    }

    Dav1dData data = {0};
    for (;;) {
        // Retry a rejected packet after get_picture, even when both calls
        // returned EAGAIN (e.g. an internally consumed invisible frame).
        if (!data.sz) {
            size_t n = fread(h, 1, 12, f);
            if (!n && feof(f) && !ferror(f)) break;
            if (n != 12) {
                fprintf(stderr, "Truncated IVF packet header\n");
                return -1;
            }
            uint32_t size = le32(h);
            if (!size || size > 256u * 1024 * 1024) {
                fprintf(stderr, "Unsupported IVF packet size: %" PRIu32 "\n", size);
                return -1;
            }
            uint8_t *payload = dav1d_data_create(&data, size);
            if (!payload) return -1;
            if (fread(payload, 1, size, f) != size) {
                fprintf(stderr, "Truncated IVF packet\n");
                dav1d_data_unref(&data);
                return -1;
            }
            data.m.timestamp = (int64_t)(le32(h + 4) | ((uint64_t)le32(h + 8) << 32));
        }
        int sent = dav1d_send_data(ctx, &data);
        if (sent < 0 && sent != DAV1D_ERR(EAGAIN)) {
            fprintf(stderr, "dav1d_send_data: %d\n", sent);
            dav1d_data_unref(&data);
            return -1;
        }
        if (receive(ctx, raw, frames) < 0) {
            if (data.sz) dav1d_data_unref(&data);
            return -1;
        }
    }

    // Drain all delayed pictures before stopping the clock.
    int got;
    do {
        got = receive(ctx, raw, frames);
    } while (got > 0);
    if (got < 0) return -1;
    return !*frames || (raw && fflush(stdout)) ? -1 : 0;
}

int main(int argc, char **argv) {
    if ((argc != 4 && argc != 5) || (argc == 5 && strcmp(argv[4], "--raw"))) {
        fprintf(stderr, "Usage: %s FILE.ivf THREADS DELAY [--raw]\n", argv[0]);
        return 2;
    }
    if (DAV1D_API_MAJOR(dav1d_version_api()) != 7) return 2;
    Dav1dSettings settings;
    dav1d_default_settings(&settings);
    settings.n_threads = parse_limit(argv[2], DAV1D_MAX_THREADS);
    settings.max_frame_delay = parse_limit(argv[3], DAV1D_MAX_FRAME_DELAY);
    settings.frame_size_limit = 8192u * 8192;
    int delay = dav1d_get_frame_delay(&settings);

    FILE *f = fopen(argv[1], "rb");
    if (!f) {
        perror(argv[1]);
        return 1;
    }
    uint64_t frames = 0, cpu_start = now_ns(CLOCK_PROCESS_CPUTIME_ID);
    uint64_t start = now_ns(CLOCK_MONOTONIC);
#ifdef RESOLUTION_TIMING
    timing.previous = start;
#endif
    Dav1dContext *ctx = NULL;
    int result = dav1d_open(&ctx, &settings);
    if (result == 0) {
        result = decode(ctx, f, argc == 5, &frames);
        dav1d_close(&ctx);
    }
    uint64_t elapsed = now_ns(CLOCK_MONOTONIC) - start;
    uint64_t cpu = now_ns(CLOCK_PROCESS_CPUTIME_ID) - cpu_start;
    fclose(f);
    size_t peak = peak_kib();
    if (result || !peak) {
        fprintf(stderr, "Decode or VmHWM measurement failed for %s\n", argv[1]);
        return 1;
    }
    fprintf(stderr, "{\"version\":\"%s\",\"frame_delay\":%d,\"frames\":%" PRIu64
                    ",\"wall_ns\":%" PRIu64 ",\"cpu_ns\":%" PRIu64 ",\"peak_kib\":%zu",
            dav1d_version(), delay, frames, elapsed, cpu, peak);
#ifdef RESOLUTION_TIMING
    if (argc == 4) {
        fprintf(stderr, ",\"first_ns\":%" PRIu64 ",\"resolution_changes\":%" PRIu64
                        ",\"change_ns\":%" PRIu64 ",\"steady_ns\":%" PRIu64,
                timing.first_ns, timing.changes, timing.change_ns, timing.steady_ns);
    }
#endif
    fputs("}\n", stderr);
    return 0;
}
