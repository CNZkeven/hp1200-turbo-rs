#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <stdio.h>
#include <windows.h>

/* Faithful -O0 (MSVC /Od equivalent) reproduction of hpygiddrv31.dll hot paths:
   - CM10::GetPixel (0x12c20), CM10::EncodeDeltaPixel (0x131d0), CM10::ProcessRow (0x12d60)
   - ERNIE 4x4 (0x162c0) + Ernie_IsSimilar (0x2ab90) + GetR/G/B (0x28e70..0x28ea0)
*/

static uint32_t get_px(const uint8_t *row, int idx) {
    const uint8_t *p = row + idx * 3;
    return (((uint32_t)p[0] << 16) | ((uint32_t)p[1] << 8) | (uint32_t)p[2]) & 0xFFFFFEu;
}
static uint8_t get_r(const uint8_t *p) { return p[0]; }
static uint8_t get_g(const uint8_t *p) { return p[1]; }
static uint8_t get_b(const uint8_t *p) { return p[2]; }
static int is_white(const uint8_t *p) { return get_r(p)==255 && get_g(p)==255 && get_b(p)==255; }
static int iabs_fn(int v) { return v < 0 ? -v : v; }

static int is_similar(int r1, int r2, int g1, int g2, int b1, int b2, int t) {
    int y1 = 5*r1 + 9*g1 + 2*b1;
    int y2 = 5*r2 + 9*g2 + 2*b2;
    if ((iabs_fn(y1 - y2) >> 4) > t) return 0;
    int cr1 = (r1 << 4) - y1, cr2 = (r2 << 4) - y2;
    if ((iabs_fn(cr1 - cr2) >> 5) > t) return 0;
    int cb1 = (b1 << 4) - y1, cb2 = (b2 << 4) - y2;
    return (iabs_fn(cb1 - cb2) >> 6) <= t;
}

static uint16_t encode_delta(uint32_t cur, uint32_t seed) {
    int dr = ((int)((cur >> 16) & 0xFF)) - ((int)((seed >> 16) & 0xFF));
    int dg = ((int)((cur >> 8) & 0xFF)) - ((int)((seed >> 8) & 0xFF));
    int db = ((int)(cur & 0xFF)) - ((int)(seed & 0xFF));
    if (dr <= 15 && dr >= -16 && dg <= 15 && dg >= -16 && db <= 30 && db >= -32) {
        return (uint16_t)(0x8000 | ((dr & 0x1F) << 10) | ((dg & 0x1F) << 5) | ((db >> 1) & 0x1F));
    }
    return 0;
}

static void write_cnt(int rem, uint8_t **p) {
    do {
        int c = rem >= 255 ? 255 : rem;
        *(*p)++ = (uint8_t)c;
        if (rem == 255) *(*p)++ = 0;
        rem -= c;
    } while (rem != 0);
}

static double now_ms(void) {
    LARGE_INTEGER f, c;
    QueryPerformanceFrequency(&f);
    QueryPerformanceCounter(&c);
    return (double)c.QuadPart * 1000.0 / (double)f.QuadPart;
}

int main(void) {
    const int w = 2480, h = 3508, stride = w * 3;
    uint8_t *photo = (uint8_t*)malloc((size_t)stride * h);
    uint8_t *office = (uint8_t*)malloc((size_t)stride * h);
    memset(office, 0xFF, (size_t)stride * h);
    for (int y = 0; y < h; y++) {
        int fy = (y * 255) / h;
        for (int x = 0; x < w; x++) {
            int fx = (x * 255) / w;
            int n = (int)(((unsigned)(x * 73856093u ^ y * 19349663u) >> 16) & 3u) - 1;
            int r = (fx * 3 + fy) / 4 + n;
            int g = (255 - fy) * 2 / 3 + fx / 3 + n;
            int b = (255 - fx) / 2 + fy / 2 + n;
            if (r < 0) r = 0; else if (r > 254) r = 254;
            if (g < 0) g = 0; else if (g > 254) g = 254;
            if (b < 0) b = 0; else if (b > 254) b = 254;
            int i = (y * w + x) * 3;
            photo[i] = (uint8_t)r; photo[i+1] = (uint8_t)g; photo[i+2] = (uint8_t)b;
            if ((y % 64) < 30 && x >= 248 && x < w - 248 && ((x ^ y) & 15) == 0) {
                office[i] = 12; office[i+1] = 12; office[i+2] = 12;
            }
        }
    }

    /* 1. True -O0 (MSVC /Od) CM10 simulation on Office & Photo */
    const uint8_t *pages[2] = { office, photo };
    const char *names[2] = { "Office Text (-O0 /Od)", "Color Photo (-O0 /Od)" };
    uint8_t *seed = (uint8_t*)malloc(stride);
    uint8_t *outbuf = (uint8_t*)malloc(stride * 2);

    for (int pi = 0; pi < 2; pi++) {
        memset(seed, 0xFF, stride);
        size_t total_out = 0;
        double t0 = now_ms();
        for (int y = 0; y < h; y++) {
            /* Original hpygiddrv31.dll CM10::ProcessRow does malloc+memset+memcpy+compress+memcpy+free per line */
            uint8_t *cur = (uint8_t*)malloc(stride);
            memset(cur, 0xFF, stride);
            memcpy(cur, pages[pi] + (size_t)y * stride, stride);
            uint8_t *op = outbuf;
            int x = 0, last = w - 1;
            uint32_t cached = 0xFFFFFEu;
            while (x < last) {
                int s0 = x;
                while (x < last && get_px(seed, x) == get_px(cur, x)) x++;
                int off = x - s0;
                if (x >= last) break;
                uint32_t px = get_px(cur, x);
                int r0 = x;
                while (x < last && get_px(cur, x) == px) x++;
                int run = x - r0;
                if (run >= 2) {
                    uint8_t pred = (cached == px) ? 0x60 : (get_px(seed, r0 + 1) == px ? 0x40 : (r0 > 0 && get_px(cur, r0 - 1) == px ? 0x20 : 0));
                    if (pred == 0) cached = px;
                    *op++ = (uint8_t)(0x80 | pred | ((off < 3 ? off : 3) << 3) | ((run - 2) < 7 ? (run - 2) : 7));
                    if (off >= 3) write_cnt(off - 3, &op);
                    if (pred == 0) {
                        uint16_t d = encode_delta(px, get_px(seed, r0));
                        if (d) { *op++ = (uint8_t)(d >> 8); *op++ = (uint8_t)d; }
                        else { uint32_t v = px >> 1; *op++ = (uint8_t)(v >> 16); *op++ = (uint8_t)(v >> 8); *op++ = (uint8_t)v; }
                    }
                    if (run >= 9) write_cnt(run - 9, &op);
                } else {
                    x = r0;
                    int l0 = x;
                    x++;
                    while (x < last && get_px(cur, x) != get_px(seed, x) && get_px(cur, x) != get_px(cur, x + 1)) x++;
                    int lrun = x - l0;
                    uint8_t pred = (cached == px) ? 0x60 : (get_px(seed, l0 + 1) == px ? 0x40 : (l0 > 0 && get_px(cur, l0 - 1) == px ? 0x20 : 0));
                    if (pred == 0) cached = px;
                    *op++ = (uint8_t)(pred | ((off < 3 ? off : 3) << 3) | ((lrun - 1) < 7 ? (lrun - 1) : 7));
                    if (off >= 3) write_cnt(off - 3, &op);
                    for (int k = (pred ? 2 : 1); k <= lrun; k++) {
                        uint32_t cp = get_px(cur, l0 + k - 1);
                        uint16_t d = encode_delta(cp, get_px(seed, l0 + k - 1));
                        if (d) { *op++ = (uint8_t)(d >> 8); *op++ = (uint8_t)d; }
                        else { uint32_t v = cp >> 1; *op++ = (uint8_t)(v >> 16); *op++ = (uint8_t)(v >> 8); *op++ = (uint8_t)v; }
                        if ((k - 8) % 255 == 0) *op++ = (uint8_t)((lrun - k) > 255 ? 255 : (lrun - k));
                    }
                }
            }
            total_out += (size_t)(op - outbuf);
            memcpy(seed, cur, stride);
            free(cur);
        }
        double ms = now_ms() - t0;
        printf("C -O0 (/Od) CM10 %-22s: %7.2f ms (out=%zu KB)\n", names[pi], ms, total_out / 1024);
    }

    /* 2. True -O0 (/Od) ERNIE 4x4 simulation on Photo */
    double t1 = now_ms();
    int merged = 0;
    for (int b = 0; b < h / 4; b++) {
        uint8_t *r0 = photo + (size_t)(b * 4 + 0) * stride;
        uint8_t *r1 = photo + (size_t)(b * 4 + 1) * stride;
        uint8_t *r2 = photo + (size_t)(b * 4 + 2) * stride;
        uint8_t *r3 = photo + (size_t)(b * 4 + 3) * stride;
        for (int blk = 0; blk < w / 4; blk++) {
            int x0 = blk * 4 * 3;
            if (!is_white(r0 + x0) && !is_white(r0 + x0 + 3) && !is_white(r1 + x0) && !is_white(r1 + x0 + 3)) {
                int ok1 = is_similar(get_r(r0+x0), get_r(r0+x0+3), get_g(r0+x0), get_g(r0+x0+3), get_b(r0+x0), get_b(r0+x0+3), 6);
                int ok2 = is_similar(get_r(r1+x0), get_r(r1+x0+3), get_g(r1+x0), get_g(r1+x0+3), get_b(r1+x0), get_b(r1+x0+3), 6);
                int ok3 = is_similar(get_r(r2+x0), get_r(r2+x0+3), get_g(r2+x0), get_g(r2+x0+3), get_b(r2+x0), get_b(r2+x0+3), 6);
                int ok4 = is_similar(get_r(r3+x0), get_r(r3+x0+3), get_g(r3+x0), get_g(r3+x0+3), get_b(r3+x0), get_b(r3+x0+3), 6);
                if (ok1 && ok2 && ok3 && ok4) {
                    merged++;
                }
            }
        }
    }
    double ernie_o0_ms = now_ms() - t1;
    printf("C -O0 (/Od) ERNIE 4x4 Photo (partial)  : %7.2f ms (matched=%d)\n", ernie_o0_ms, merged);

    free(outbuf); free(seed); free(office); free(photo);
    return 0;
}
