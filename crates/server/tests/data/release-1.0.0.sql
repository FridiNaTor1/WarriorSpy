-- A test database written by WarriorSpy 1.0.0 (tests/old_database.rs). No real accounts.
BEGIN TRANSACTION;
CREATE TABLE accounts (
            id INTEGER PRIMARY KEY, game BLOB, nick TEXT COLLATE NOCASE,
            salt BLOB, verifier BLOB, scheme TEXT NOT NULL DEFAULT 'md5-scrypt$14$8$1', created INTEGER NOT NULL DEFAULT 0, nick_changed INTEGER NOT NULL DEFAULT 0, password_changed INTEGER NOT NULL DEFAULT 0, email TEXT, admin INTEGER NOT NULL DEFAULT 0, disabled INTEGER NOT NULL DEFAULT 0, UNIQUE(game,nick));
INSERT INTO "accounts" VALUES(1,X'7465737467616D65','Alpha',X'7C7BAD6B43212915F01B291E0D5D12DA',X'A2CB3892B48CDCE5AF94B45A6BA47CD65E82C99119E6CA2F12526AD6CDDADEB7A388B96EEC6CBED30966D35ACA9711D106AB2064B17250F5E05D0B3F28A1FBA9','scrypt$4$8$2',1798507747,0,1798507747,NULL,0,0);
INSERT INTO "accounts" VALUES(2,X'7465737467616D65','Bravo',X'95602FA884F880F177762953BFD475A0',X'78EEF22968EBB6897E615AEB81D5AA2DEC6EC4D07170D6BA61C889A06834312FECCC52EBC5F5F8622EE20FC4D225F88E957B07AD32DC429CF4BB7F8881D61F1C','scrypt$4$8$2',1798507747,0,1798507747,NULL,0,0);
INSERT INTO "accounts" VALUES(3,X'7465737467616D65','Delta',X'1EF5F70F7E23D50C61E75D02148CE3F9',X'FD10EC9D7785872ED4A95D3CA49F63E908B4723D4BC5E7B6AE038CF0F313DAD3E28D00732DB627E19CF263A8A9C884A04346398D69DC662ED328E9E7FA90F07F','scrypt$4$8$2',1798507747,1798507752,1798507747,NULL,0,0);
CREATE TABLE admin_log (id INTEGER PRIMARY KEY, time INTEGER NOT NULL,
            admin INTEGER NOT NULL, action TEXT NOT NULL, target INTEGER, detail TEXT NOT NULL DEFAULT '');
CREATE TABLE cloud (
            account INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
            data BLOB NOT NULL, size INTEGER NOT NULL, sha BLOB NOT NULL, uploaded INTEGER NOT NULL,
            saved INTEGER NOT NULL, platform TEXT NOT NULL, version TEXT NOT NULL, profile TEXT NOT NULL);
INSERT INTO "cloud" VALUES(1,X'78DA4B54284E2C4B55C84F5348CC53C8CF4951484FCC4D05004DA4072E',21,X'EC8625674B4F23B6C9D300A3F98691702A142E113B688C253A19411F2E80C7AD',1798507751,1700000000,'linux','1.0.0','Profile');
CREATE TABLE friends (
            account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
            other INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
            state INTEGER NOT NULL, since INTEGER NOT NULL, PRIMARY KEY(account, other));
INSERT INTO "friends" VALUES(2,1,2,1798507748);
INSERT INTO "friends" VALUES(1,2,2,1798507748);
INSERT INTO "friends" VALUES(3,1,1,1798507749);
CREATE TABLE invites (
            token BLOB PRIMARY KEY,
            account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
            other INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
            room TEXT NOT NULL, expires INTEGER NOT NULL, answer INTEGER NOT NULL DEFAULT 0,
            UNIQUE(account, other));
CREATE TABLE sessions (
            id BLOB PRIMARY KEY, account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
            csrf BLOB NOT NULL, created INTEGER NOT NULL, seen INTEGER NOT NULL, ip TEXT);
INSERT INTO "sessions" VALUES(X'2A0D454C20ADBB3EC45B5963745A19E5BA1C7FC3B6DA2A3B74304E6BCFA9A365',3,X'EF4F6A2067B13B94C2767A856B1EBF0E2408CBC29C6CFF6D80AB4F8143EBFF56',1798507751,1798507751,'127.0.0.1');
CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
INSERT INTO "settings" VALUES('news','Also Check out our website! at warriorspy.fridinator.fo');
CREATE TABLE title_board_disputes (
            number INTEGER NOT NULL REFERENCES title_board_results(number) ON DELETE CASCADE,
            by INTEGER NOT NULL, PRIMARY KEY(number, by)) WITHOUT ROWID;
CREATE TABLE title_board_games (
            account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, title TEXT NOT NULL,
            session BLOB NOT NULL, PRIMARY KEY(account, title, session)) WITHOUT ROWID;
INSERT INTO "title_board_games" VALUES(1,'testgame',X'06060606060606060606060606060606');
CREATE TABLE title_board_ids (
            account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, title TEXT NOT NULL,
            id BLOB NOT NULL, PRIMARY KEY(account, title, id)) WITHOUT ROWID;
INSERT INTO "title_board_ids" VALUES(1,'testgame',X'05050505050505050505050505050505');
CREATE TABLE title_board_missing (
            title TEXT NOT NULL, board INTEGER NOT NULL, content TEXT NOT NULL, times INTEGER NOT NULL,
            first INTEGER NOT NULL, last INTEGER NOT NULL, PRIMARY KEY(title, board, content));
CREATE TABLE title_board_results (
            number INTEGER PRIMARY KEY, account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
            title TEXT NOT NULL, id BLOB NOT NULL, board INTEGER NOT NULL, session BLOB, time INTEGER NOT NULL,
            seconds INTEGER NOT NULL, columns TEXT NOT NULL, counters TEXT NOT NULL, content TEXT NOT NULL,
            version TEXT NOT NULL, platform TEXT NOT NULL, digest BLOB NOT NULL, witness BLOB NOT NULL,
            mark INTEGER NOT NULL, replay BLOB);
INSERT INTO "title_board_results" VALUES(1,1,'testgame',X'05050505050505050505050505050505',0,X'06060606060606060606060606060606',1798507751,300,'{"score":850}','[]','abcd','1.0.0','linux',X'589EFF4A8CD9B8D5',X'',0,NULL);
CREATE TABLE title_board_totals (
            account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, title TEXT NOT NULL,
            board INTEGER NOT NULL, games INTEGER NOT NULL, columns TEXT NOT NULL, counters TEXT NOT NULL,
            rating INTEGER NOT NULL, behind INTEGER NOT NULL, since INTEGER NOT NULL,
            PRIMARY KEY(account, title, board));
INSERT INTO "title_board_totals" VALUES(1,'testgame',0,1,'{"score":850}','[]',850,-850,1798507751);
CREATE TABLE title_cloud (
            account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, title TEXT NOT NULL,
            data BLOB NOT NULL, size INTEGER NOT NULL, sha BLOB NOT NULL, uploaded INTEGER NOT NULL,
            saved INTEGER NOT NULL, platform TEXT NOT NULL, version TEXT NOT NULL, profile TEXT NOT NULL,
            PRIMARY KEY(account, title));
CREATE TABLE title_devices (
            id BLOB PRIMARY KEY, account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
            name TEXT NOT NULL, platform TEXT NOT NULL, created INTEGER NOT NULL, used INTEGER NOT NULL,
            password_changed INTEGER NOT NULL);
INSERT INTO "title_devices" VALUES(X'B44E7E984AAC41EF649F07333CE19201164B06340B599A383EB68320B2FE585F',1,'Deck','linux',1798507747,1798507747,1798507747);
CREATE TABLE title_names (
            game BLOB NOT NULL, nick TEXT NOT NULL COLLATE NOCASE,
            account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, until INTEGER NOT NULL,
            PRIMARY KEY(game, nick));
INSERT INTO "title_names" VALUES(X'7465737467616D65','Charlie',3,1806283752);
CREATE TABLE title_passwords (
            account INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
            salt BLOB NOT NULL, small INTEGER NOT NULL);
INSERT INTO "title_passwords" VALUES(1,X'7C7BAD6B43212915F01B291E0D5D12DA',1);
INSERT INTO "title_passwords" VALUES(2,X'95602FA884F880F177762953BFD475A0',1);
INSERT INTO "title_passwords" VALUES(3,X'1EF5F70F7E23D50C61E75D02148CE3F9',1);
CREATE TABLE title_played (
            account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, title TEXT NOT NULL,
            first INTEGER NOT NULL, last INTEGER NOT NULL, seconds INTEGER NOT NULL,
            PRIMARY KEY(account, title));
INSERT INTO "title_played" VALUES(1,'testgame',1798507747,1798507748,1);
INSERT INTO "title_played" VALUES(2,'testgame',1798507748,1798507749,1);
INSERT INTO "title_played" VALUES(3,'testgame',1798507749,1798507751,1);
CREATE INDEX sessions_account ON sessions(account);
CREATE INDEX friends_other ON friends(other);
CREATE INDEX title_names_account ON title_names(account);
CREATE INDEX title_devices_account ON title_devices(account);
CREATE INDEX title_board_order ON title_board_totals(title, board, behind, since, account);
CREATE INDEX title_board_results_account ON title_board_results(account, title, number);
CREATE INDEX title_board_results_session ON title_board_results(session);
CREATE INDEX title_board_results_disputed ON title_board_results(number) WHERE mark=2;
CREATE INDEX title_board_disputes_by ON title_board_disputes(by);
CREATE INDEX title_accounts_disabled ON accounts(id) WHERE disabled=1;
CREATE INDEX title_accounts_looks ON accounts(game, replace(replace(replace(lower(nick),'i','l'),'1','l'),'0','o'));
CREATE TRIGGER title_accounts_stay BEFORE DELETE ON accounts
            BEGIN SELECT RAISE(ABORT, 'an account keeps its row: its number is never given again'); END;
CREATE TRIGGER title_accounts_number BEFORE UPDATE OF id ON accounts WHEN NEW.id IS NOT OLD.id
            BEGIN SELECT RAISE(ABORT, 'an account keeps its number'); END;
COMMIT;
