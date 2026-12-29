/* SPDX-License-Identifier: MIT
 *
 * WarriorSpy for games in C and C++: the requests about what a player does, plays and has earned, and their answers
 * (docs/PROTOCOL.md, "What players do"). Only this header, C99, no library and no memory of its own.
 *
 * It makes the plain bytes of a request and reads the plain bytes of an answer. The game's own account channel seals
 * and sends them: one request for each connection.
 *
 *     ws_request r;
 *     ws_playing(&r, "mygame", key, WS_MATCH, "race", "canyon");
 *     size = my_channel(r.bytes, r.size, answer, sizeof answer);
 *     int seconds = ws_next_report(answer, size);       // ask again after that long; -1: see ws_status()
 */
#ifndef WARRIORSPY_H
#define WARRIORSPY_H

#include <stddef.h>
#include <stdint.h>
#include <string.h>

#ifdef __cplusplus
extern "C" {
#endif

#define WS_MAX_REQUEST 496  /* plain bytes of the longest request */
#define WS_MAX_ANSWER 4096  /* the longest answer to these requests is shorter */
#define WS_FRIENDS_EACH 16  /* friends in one answer at most */
#define WS_RECORDS_EACH 19  /* achievement records in one field at most */
#define WS_FIRST_AVATAR 1   /* of who chose none, and for every number that the game has no picture for */

enum { WS_OP_PLAYING = 13, WS_OP_ACHIEVEMENTS, WS_OP_PLAYER, WS_OP_FRIENDS, WS_OP_PRIVACY, WS_OP_AVATAR };

enum {
    WS_OK = 0,
    WS_BAD_REQUEST = 1,
    WS_DENIED = 2,   /* the key does not count any more: stop asking until the player signs in again */
    WS_LIMITED = 4,  /* too often */
    WS_DISABLED = 6, /* the title is unknown there or has no such service */
    WS_NOBODY = 8,   /* no such player, or it does not show this */
    WS_DAMAGED = -1  /* not an answer */
};

typedef enum { WS_STOPPED, WS_MENUS, WS_LOBBY, WS_MATCH } ws_doing;

typedef struct {
    unsigned char bytes[WS_MAX_REQUEST];
    size_t size; /* 0: something did not fit */
} ws_request;

typedef struct {
    uint8_t number;
    int64_t earned; /* Unix time, 0: not yet */
    uint32_t progress;
} ws_record;

typedef struct {
    const unsigned char *data;
    size_t size;
} ws_text; /* a part of the answer, without a zero at its end */

typedef struct {
    ws_text account, name;
    ws_text state; /* offline, menus, lobby, match, or hidden: then all that follows is empty */
    ws_text title, label, mode, place;
    int64_t since;  /* seconds since the game began that is played now */
    int64_t played; /* seconds played in the asking title */
    int64_t last;   /* when last, Unix time */
    int64_t earned; /* achievements earned in the asking title */
} ws_card;

/* Reads the fields of an answer one after the other. */
typedef struct {
    const unsigned char *at, *end;
} ws_reader;

static inline void ws_add(ws_request *r, const void *data, size_t size) {
    if (!r->size || size > 255 || r->size + 1 + size > WS_MAX_REQUEST) {
        r->size = 0;
        return;
    }
    r->bytes[r->size++] = (unsigned char)size;
    if (size)
        memcpy(r->bytes + r->size, data, size);
    r->size += size;
}

static inline void ws_add_text(ws_request *r, const char *text) { ws_add(r, text, text ? strlen(text) : 0); }

/* Any request that signs in with a device key of 32 bytes. */
static inline void ws_begin(ws_request *r, int op, const char *title, const unsigned char *key) {
    r->bytes[0] = (unsigned char)op;
    r->size = 1;
    ws_add_text(r, title);
    ws_add(r, "", 0);
    ws_add(r, key, 32);
}

/* What the player does, at every change and then as often as the answer says. mode and place: words of the game with
 * letters, digits, _ and -, at most 32; may be empty. */
static inline void ws_playing(ws_request *r, const char *title, const unsigned char *key, ws_doing doing,
                              const char *mode, const char *place) {
    char state = (char)('0' + (int)doing);
    ws_begin(r, WS_OP_PLAYING, title, key);
    ws_add(r, &state, 1);
    ws_add_text(r, mode);
    ws_add_text(r, place);
}

/* Adds a machine's achievements to the account's (count 0: only reads them). At most WS_RECORDS_EACH at once. */
static inline void ws_achievements(ws_request *r, const char *title, const unsigned char *key,
                                   const ws_record *records, size_t count) {
    unsigned char data[WS_RECORDS_EACH * 13];
    size_t i;
    int k;
    ws_begin(r, WS_OP_ACHIEVEMENTS, title, key);
    if (count > WS_RECORDS_EACH) {
        r->size = 0;
        return;
    }
    for (i = 0; i < count; i++) {
        data[i * 13] = records[i].number;
        for (k = 0; k < 8; k++)
            data[i * 13 + 1 + (size_t)k] = (unsigned char)((uint64_t)records[i].earned >> (56 - 8 * k));
        for (k = 0; k < 4; k++)
            data[i * 13 + 9 + (size_t)k] = (unsigned char)(records[i].progress >> (24 - 8 * k));
    }
    if (count)
        ws_add(r, data, count * 13);
}

/* One player and its achievements; account NULL or "": the player itself. */
static inline void ws_player(ws_request *r, const char *title, const unsigned char *key, const char *account) {
    ws_begin(r, WS_OP_PLAYER, title, key);
    ws_add_text(r, account);
}

/* Up to WS_FRIENDS_EACH friends from this place on; 0 is the first. */
static inline void ws_friends(ws_request *r, const char *title, const unsigned char *key, unsigned from) {
    char digits[12];
    size_t at = sizeof digits;
    do
        digits[--at] = (char)('0' + from % 10);
    while ((from /= 10) != 0);
    ws_begin(r, WS_OP_FRIENDS, title, key);
    ws_add(r, digits + at, sizeof digits - at);
}

/* who: "friends", "everybody" or "nobody"; NULL only asks. */
static inline void ws_privacy(ws_request *r, const char *title, const unsigned char *key, const char *who) {
    ws_begin(r, WS_OP_PRIVACY, title, key);
    if (who)
        ws_add_text(r, who);
}

/* The picture that the player chose in this game: 1 to 255, all else is the first; below 0 it only asks. */
static inline void ws_avatar(ws_request *r, const char *title, const unsigned char *key, int number) {
    char digits[3];
    size_t at = sizeof digits;
    ws_begin(r, WS_OP_AVATAR, title, key);
    if (number < 0)
        return;
    if (number == 0 || number > 255)
        number = WS_FIRST_AVATAR;
    do
        digits[--at] = (char)('0' + number % 10);
    while ((number /= 10) != 0);
    ws_add(r, digits + at, sizeof digits - at);
}

/* The status of an answer; the reader stands at its first field. */
static inline int ws_status(ws_reader *in, const void *answer, size_t size) {
    in->at = (const unsigned char *)answer;
    in->end = in->at + size;
    if (!size)
        return WS_DAMAGED;
    return *in->at++;
}

/* The next field; 0 when there is none. */
static inline int ws_next(ws_reader *in, ws_text *out) {
    if (in->at == in->end || (size_t)(in->end - in->at) < 1u + *in->at) {
        in->at = in->end;
        out->data = in->end;
        out->size = 0;
        return 0;
    }
    out->size = *in->at++;
    out->data = in->at;
    in->at += out->size;
    return 1;
}

/* A field as a number, 0 when it is none. */
static inline int64_t ws_number(ws_text text) {
    int64_t value = 0;
    size_t i;
    if (text.size > 18)
        return 0;
    for (i = 0; i < text.size; i++) {
        if (text.data[i] < '0' || text.data[i] > '9')
            return 0;
        value = value * 10 + (text.data[i] - '0');
    }
    return value;
}

/* Seconds until the next report, or -1 when the server refused this one. */
static inline int ws_next_report(const void *answer, size_t size) {
    ws_reader in;
    ws_text text;
    if (ws_status(&in, answer, size) != WS_OK || !ws_next(&in, &text))
        return -1;
    return ws_number(text) > 0 && ws_number(text) < 3600 ? (int)ws_number(text) : 60;
}

/* The next player of an answer to ws_player or ws_friends (there after the field with their number, which ws_next
 * reads); 0 when there is none. */
static inline int ws_next_card(ws_reader *in, ws_card *out) {
    ws_text since, played, last, earned;
    int good = ws_next(in, &out->account) && ws_next(in, &out->name) && ws_next(in, &out->state) &&
               ws_next(in, &out->title) && ws_next(in, &out->label) && ws_next(in, &out->mode) &&
               ws_next(in, &out->place) && ws_next(in, &since) && ws_next(in, &played) && ws_next(in, &last) &&
               ws_next(in, &earned);
    if (!good)
        return 0;
    out->since = ws_number(since);
    out->played = ws_number(played);
    out->last = ws_number(last);
    out->earned = ws_number(earned);
    return 1;
}

/* Record `at` of a field with achievements; 0 when it has no such one. */
static inline int ws_record_at(ws_text field, size_t at, ws_record *out) {
    const unsigned char *data;
    uint64_t earned = 0;
    int k;
    if (field.size % 13 || at >= field.size / 13)
        return 0;
    data = field.data + at * 13;
    for (k = 1; k < 9; k++)
        earned = earned << 8 | data[k];
    out->number = data[0];
    out->earned = (int64_t)earned;
    out->progress = (uint32_t)data[9] << 24 | (uint32_t)data[10] << 16 | (uint32_t)data[11] << 8 | data[12];
    return 1;
}

/* The avatar of an account in an answer to ws_avatar; account 0: the player's own. Always 1 to 255: also for an
 * account that is not in it, and for an answer that is none. */
static inline int ws_avatar_of(const void *answer, size_t size, int64_t account) {
    ws_reader in;
    ws_text text;
    size_t at;
    int k;
    if (ws_status(&in, answer, size) != WS_OK || !ws_next(&in, &text))
        return WS_FIRST_AVATAR;
    if (!account) {
        int64_t own = ws_number(text);
        return own > 0 && own < 256 ? (int)own : WS_FIRST_AVATAR;
    }
    while (ws_next(&in, &text)) {
        for (at = 0; at + 9 <= text.size; at += 9) {
            uint64_t found = 0;
            for (k = 0; k < 8; k++)
                found = found << 8 | text.data[at + (size_t)k];
            if (found == (uint64_t)account)
                return text.data[at + 8] ? text.data[at + 8] : WS_FIRST_AVATAR;
        }
    }
    return WS_FIRST_AVATAR;
}

#ifdef __cplusplus
}
#endif
#endif
