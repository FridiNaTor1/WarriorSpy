/* SPDX-License-Identifier: MIT */
/* For the test of warriorspy.h: `check request NAME` writes a request, `check answer NAME` reads an answer. */
#include "warriorspy.h"

#include <stdio.h>

static void print(ws_text text) { printf("%.*s|", (int)text.size, (const char *)text.data); }

int main(int count, char **words) {
    static unsigned char answer[WS_MAX_ANSWER];
    unsigned char key[32];
    ws_request r;
    ws_reader in;
    ws_text text;
    ws_card card;
    ws_record record, both[2] = {{1, 1700000000, 1}, {9, 0, 4000000000u}};
    size_t size, i;
    memset(key, 7, sizeof key);
    if (count != 3)
        return 2;
    r.size = 0;
    if (!strcmp(words[1], "request")) {
        if (!strcmp(words[2], "playing")) ws_playing(&r, "rerun", key, WS_MATCH, "race", "dw_DS2_Arena");
        if (!strcmp(words[2], "achievements")) ws_achievements(&r, "rerun", key, both, 2);
        if (!strcmp(words[2], "read")) ws_achievements(&r, "rerun", key, NULL, 0);
        if (!strcmp(words[2], "player")) ws_player(&r, "rerun", key, "12");
        if (!strcmp(words[2], "friends")) ws_friends(&r, "rerun", key, 160);
        if (!strcmp(words[2], "privacy")) ws_privacy(&r, "rerun", key, "nobody");
        if (!strcmp(words[2], "avatar")) ws_avatar(&r, "rerun", key, 207);
        if (!strcmp(words[2], "avatar?")) ws_avatar(&r, "rerun", key, -1);
        if (!strcmp(words[2], "avatar!")) ws_avatar(&r, "rerun", key, 256);
        if (!strcmp(words[2], "long")) ws_achievements(&r, "rerun", key, both, 20);
        fwrite(r.bytes, 1, r.size, stdout);
        return 0;
    }
    size = fread(answer, 1, sizeof answer, stdin);
    printf("%d ", ws_status(&in, answer, size));
    if (!strcmp(words[2], "report")) printf("%d", ws_next_report(answer, size));
    if (!strcmp(words[2], "avatar")) {
        for (i = 0; i < 5; i++) printf("%d ", ws_avatar_of(answer, size, (int64_t)i));
        return 0;
    }
    if (!strcmp(words[2], "friends") && ws_next(&in, &text)) printf("of %d ", (int)ws_number(text));
    while (strcmp(words[2], "report") && ws_next_card(&in, &card)) {
        print(card.account), print(card.name), print(card.state), print(card.label), print(card.place);
        printf("%d %d %ld %d ", (int)card.since, (int)card.played, (long)card.last, (int)card.earned);
        if (strcmp(words[2], "player")) continue;
        while (ws_next(&in, &text))
            for (i = 0; ws_record_at(text, i, &record); i++)
                printf("%d:%ld:%u ", record.number, (long)record.earned, record.progress);
    }
    return 0;
}
