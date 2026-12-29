// SPDX-License-Identifier: BSD-2-Clause
// Run against each library with the same AOSP headers.
#include <dav1d/dav1d.h>
#include <assert.h>
#include <stdlib.h>
#include <string.h>

static void release(const uint8_t *ptr, void *cookie) {
    ++*(int *)cookie;
    free((void *)ptr);
}

int main(void) {
    // Same 3x5 gray I420 key frame as in rust_api.rs.
    static const uint8_t frame[] = {
        0x12,0,0x0a,9,0,0,0,0,0x95,0x0d,0xaf,0x98,4,0x32,6,0x10,0,0x80,0,4,0x80
    };
    assert(DAV1D_API_MAJOR(dav1d_version_api()) == DAV1D_API_VERSION_MAJOR);
    Dav1dSettings s;
    dav1d_default_settings(&s);
    assert(s.inloop_filters == DAV1D_INLOOPFILTER_ALL);
    assert(s.apply_grain && !s.output_invisible_frames);
    s.n_threads = 1;
    assert(dav1d_get_frame_delay(&s) == 1);
    Dav1dSequenceHeader seq;
    assert(!dav1d_parse_sequence_header(&seq, frame, sizeof(frame)));
    assert(seq.max_width == 3 && seq.max_height == 5);
    Dav1dContext *ctx = NULL;
    assert(!dav1d_open(&ctx, &s) && ctx);

    Dav1dData data = {0};
    uint8_t *bytes = malloc(sizeof(frame)), *tag = malloc(1);
    assert(bytes && tag);
    memcpy(bytes, frame, sizeof(frame));
    *tag = 42;
    int packets = 0, tags = 0;
    assert(!dav1d_data_wrap(&data, bytes, sizeof(frame), release, &packets));
    assert(!dav1d_data_wrap_user_data(&data, tag, release, &tags));
    data.m.timestamp = 123;
    assert(!dav1d_send_data(ctx, &data));
    assert(!data.sz && !data.data);
    Dav1dPicture pic = {0};
    assert(!dav1d_get_picture(ctx, &pic));
    assert(pic.p.w == 3 && pic.p.h == 5 && pic.p.bpc == 8);
    assert(pic.p.layout == DAV1D_PIXEL_LAYOUT_I420 && pic.m.timestamp == 123);
    enum Dav1dEventFlags flags;
    assert(!dav1d_get_event_flags(ctx, &flags) && (flags & DAV1D_EVENT_FLAG_NEW_SEQUENCE));
    assert(!dav1d_get_event_flags(ctx, &flags) && !flags);
    dav1d_flush(ctx);
    dav1d_close(&ctx);
    assert(!ctx && packets == 1 && tags == 0);
    assert(pic.m.user_data.data == tag && *pic.m.user_data.data == 42);
    assert(*(uint8_t *)pic.data[0] == 128);
    dav1d_picture_unref(&pic);
    assert(!pic.data[0] && tags == 1);
    return 0;
}
