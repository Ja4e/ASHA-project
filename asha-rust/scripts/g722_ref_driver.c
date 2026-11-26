// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

/*
 * Differential reference driver for the bundled G.722 encoder.
 *
 * Links the UNMODIFIED g722/g722_encode.c and replays a PCM stream in
 * configurable chunk sizes, writing the encoded bytes to stdout and the
 * complete observable encoder state after every call to a state file.
 * The Rust crate asha-g722 replays the identical call sequences and must
 * reproduce both, byte for byte.
 *
 * usage: g722_ref_driver <rate> <chunk_spec> <state_file>
 *   stdin:  s16le PCM (even sample count; odd chunks are rejected —
 *           the C encoder's own TODO flags the odd-length path as a
 *           buffer overrun, so it is never exercised here)
 *   stdout: encoded bytes (one per sample pair)
 *   state_file: one line per call: "<call> <nbytes> <100 ints>"
 *           ints = per band {s sp sz r[3] a[3] ap[3] p[3] d[7] b[7]
 *           bp[7] nb det} for band 0 then band 1, then x[24]
 */

#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "g722_enc_dec.h"

static void dump_state(FILE *f, int call, int nbytes, const g722_encode_state_t *s)
{
    fprintf(f, "%d %d", call, nbytes);
    for (int b = 0; b < 2; b++)
    {
        const g722_band_t *band = &s->band[b];
        fprintf(f, " %d %d %d", band->s, band->sp, band->sz);
        for (int i = 0; i < 3; i++) fprintf(f, " %d", band->r[i]);
        for (int i = 0; i < 3; i++) fprintf(f, " %d", band->a[i]);
        for (int i = 0; i < 3; i++) fprintf(f, " %d", band->ap[i]);
        for (int i = 0; i < 3; i++) fprintf(f, " %d", band->p[i]);
        for (int i = 0; i < 7; i++) fprintf(f, " %d", band->d[i]);
        for (int i = 0; i < 7; i++) fprintf(f, " %d", band->b[i]);
        for (int i = 0; i < 7; i++) fprintf(f, " %d", band->bp[i]);
        fprintf(f, " %d %d", band->nb, band->det);
    }
    for (int i = 0; i < 24; i++) fprintf(f, " %d", s->x[i]);
    fprintf(f, "\n");
}

int main(int argc, char **argv)
{
    if (argc != 4)
    {
        fprintf(stderr, "usage: %s <rate> <chunk_spec> <state_file>\n", argv[0]);
        return 2;
    }
    unsigned int rate = (unsigned int) strtoul(argv[1], NULL, 10);

    int sizes[64];
    int nsizes = 0;
    {
        char *spec = strdup(argv[2]);
        for (char *tok = strtok(spec, ","); tok && nsizes < 64; tok = strtok(NULL, ","))
        {
            sizes[nsizes] = atoi(tok);
            if (sizes[nsizes] <= 0 || sizes[nsizes] > 65536 || (sizes[nsizes] & 1))
            {
                fprintf(stderr, "bad chunk size '%s' (must be even, 2..65536)\n", tok);
                free(spec);
                return 2;
            }
            nsizes++;
        }
        free(spec);
    }
    if (nsizes == 0)
    {
        fprintf(stderr, "empty chunk spec\n");
        return 2;
    }

    FILE *sf = fopen(argv[3], "w");
    if (!sf)
    {
        perror("state file");
        return 2;
    }

    g722_encode_state_t state;
    g722_encode_init(&state, rate, 0);
    dump_state(sf, 0, 0, &state);

    static int16_t in[65536];
    static uint8_t out[32768];
    int call = 0;
    int size_idx = 0;
    for (;;)
    {
        int want = sizes[size_idx % nsizes];
        size_t got = fread(in, sizeof(int16_t), want, stdin);
        if (got == 0)
            break;
        if (got & 1)
        {
            /* Never exercise the reference's odd-length overrun. */
            fprintf(stderr, "odd chunk (%zu samples) rejected\n", got);
            fclose(sf);
            return 3;
        }
        int m = g722_encode(&state, out, in, (int) got);
        fwrite(out, 1, m, stdout);
        dump_state(sf, ++call, m, &state);
        if (got < (size_t) want)
            break;
        size_idx++;
    }
    fclose(sf);
    return 0;
}
