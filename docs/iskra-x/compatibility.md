# Совместимость Marmot и расширений Iskra

Срез на 8 декабря 2026 года, версии в [исследовании upstream](<../../research_notes/Архитектура Искры этап 0/upstream.md>). Номера IIP — рабочие названия из [спецификации Iskra X](ISKRA_X.md#18-iip--iskra-improvement-proposals). Ниже зафиксированы соответствия, пробелы и ожидаемое поведение при отсутствии поддержки. Таблица не вводит IIP, виды событий или wire format.

## Два профиля

| Профиль | Обязательные возможности | Что показывает клиент |
|---|---|---|
| Нативный Iskra X | Гибридный постквантовый режим, доверенная Root/Device-идентичность и все согласованные возможности Iskra X. Одинаковая криптографическая политика на iOS, iPadOS, macOS, Android и Web. | Нативный чат создаётся по умолчанию. При несовместимости, подмене или отсутствии обязательной capability действие останавливается с объяснением. |
| Стандартный Marmot | Отправка и получение текста, базовая идентификация и поиск по публичному ключу Nostr, обмен через стандартное реле. Нужен собеседник с совместимой версией Marmot. | Отдельный чат с явным подтверждением и постоянным указанием, что постквантовых гарантий нет. |

Обычный Nostr-клиент без Marmot видит доступные публичные данные по `npub`. В обоих профилях используются стандартные реле. Релей подтверждает приём события, а режим чата, Root и MLS проверяют участники. Классический профиль сохраняет нормативную форму базового `kind 9`. Он не разделяет ключи, roster и историю с нативной группой. Отсутствие внешней реализации IIP не блокирует нативные функции. [Политика продукта](ISKRA_X.md#11-стратегия-совместимости-и-границы-экосистемы), [криптографический профиль](cryptography.md)

## Возможности стандартного Marmot

Строка о базовом тексте и обнаружении описывает обязательную внешнюю совместимость. Остальные строки фиксируют то, что можно переиспользовать и проверить отдельно.

| Возможность | Стандартная опора | Граница проверки |
|---|---|---|
| Контакт, приглашение, базовый текст | `npub`/`nostr:` по NIP-19/21, KeyPackage `30443`, подписанный account proof `0x8009`, Welcome rumor `444` внутри NIP-59, envelope `445`, inner kind `9` в MLS | Проверить обе стороны и офлайн catch-up у внешнего клиента. V1 proof не допускать в текущий v2-профиль. [Identity proof][proof], [Nostr binding][binding], [App payload][payload] |
| Группы и безопасность MLS | RFC 9420 через OpenMLS/MDK, Marmot admin-policy, capabilities, групповая маршрутизация и convergence | При неполной поддержке опционального расширения базовая группа может работать без него. Если функция обязательна для обещанной модели безопасности, создание/добавление явно блокируется. [Identity and capabilities][identity], [Convergence][convergence] |
| Опросы, реакция, редактирование | NIP-88 kinds `1068`/`1018`, inner реакция kind `7` присутствует в MDK и упоминается в account-sync, edit kind `1009` принят в Marmot | Проверить общую интерпретацию ответов, реакций/привязки к вложению и порядок нескольких редакций. UI хранит видимую отметку редактирования без истории версий. [App payload][payload], [History][sync], [MDK intent][intent] |
| Базовое зашифрованное вложение | Media v2, `imeta`, ChaCha20-Poly1305, несколько locators, Blossom | Тест одного файла на реальном peer, включая проверку байтов и ciphertext. Этого недостаточно для 10 ГБ, resume и одноразового кеша. [Media v2][media], [Blossom][blossom] |
| Уведомления | Принятый optional `marmot-push-v1` и Transponder, сигнал отдельно от состояния группы | MDK Frozen cursor — опора для NSE. APNs/FCM, гонки, locked device и три режима preview требуют проверки. До расшифровки доступен нейтральный fallback. [Push][push], [Transponder][transponder] |
| Мультирелей и локальный поиск | NIP-01, NIP-65, Marmot routing, проверяемые Nostr события, локальные проекции MDK | Поиск текста приватных чатов локален. Обнаружение людей и пользовательский сетевой маршрут имеют отдельные правила. Ни ACK, ни `EOSE`, ни часы реле не являются глобальной финальностью. [NIP-01][nip01], [NIP-65][nip65], [Durability][durability] |

## Что остаётся кандидатом в IIP

| IIP | Переиспользуемое | Остаток и поведение стороннего клиента |
|---|---|---|
| **01 Account Root Identity** | Базовая account identity Nostr и MLS proof | Устройства имеют общий npub и отдельные MLS leaves. Внешний клиент видит стандартный аккаунт. Привязка Root ID ↔ npub, проверка доверия и полномочия Root остаются задачей Iskra. [ADR-02](adr.md), [Marmot identity][identity] |
| **02 Device Authorization and Revocation** | `0x800d`, draft device group/roster `0x800e`, device tag `0x800f` и SAS pairing MDK | Явная выдача общего nsec и независимое создание ключей нового устройства, полномочия реестра, конфликт и свежесть, отзыв MLS/Vault/push. При утечке nsec нужна ротация аккаунта. Для соблюдения запрета автоотзыва требуется проверить `keep_while_inactive`. В чужих группах удаление ожидает capability или админа. [Device group][devices], [Account devices][account-devices], [Pairing][pairing] |
| **03 Identity Rotation** | Nostr различает независимые pubkeys, MLS защищает переходы состояния группы | Root-авторизованный переход и проверка контактом, rejoin/Remove, aliases, предупреждения и checkpoint. Сторонний клиент продолжает видеть прежний и новый npub как разные identity. [NIP-01][nip01], [Marmot identity][identity] |
| **04 Recovery Kit** | Draft Marmot Recovery Key v2 и backup archives | Независимые пароль + 256-битный Recovery Key + Kit с Root/nsec/Vault/channel secrets, проверяемый экспорт, версия и KDF. При неподтверждённой актуальности открывается доступная архивная история. Вход и управление ждут подтверждения. Активный MLS state не включать. [Account sync][sync], [ADR-04](adr.md) |
| **05 Vault and History Sync** | Draft upstream history bundles и backups | Источники S3/WebDAV/iCloud/Drive/Blossom/файл, зеркала, мердж/tombstones и собственный locator, отображение пробелов, экспорт, отсутствие одноразовых media. История не восстанавливает текущую эпоху. Совместимость подмножеств проверяется отдельно. [History and backups][sync] |
| **06 Private Profile** | NIP-01 kind `0`, NIP-24 для открытых полей | Шифрование остальных полей, видимость и исключения, локальный контроль offline. Внешний клиент видит открытые поля. Старые общедоступные копии остаются. [NIP-01][nip01], [NIP-24][nip24] |
| **07 Iskra Names** | NIP-05 проверяет HTTPS-отображение `name@domain` в Nostr key | Глобальный ASCII `@username`, подпись регистратора, множество зеркал, монотонная актуальность и переход имён. Обновление алиаса не перепривязывает чат. Внешний клиент может понимать NIP-05 представление, если оно опубликовано. [NIP-05][nip05] |
| **08 Presence and Typing** | MLS app payload, NIP-40 expiry в подходящих внешних случаях | Только E2EE recipient scope, TTL, настройки per-field и независимость read/typing/presence. Внутренние device heartbeat kind `457` и публичный NIP-38 не заменяют эту семантику. Без поддержки никаких публичных сигналов. [Device group][devices], [NIP-40][nip40] |
| **09 Message Lifecycle** | Marmot edit `1009`, MDK author delete kind `5` как inner event, draft admin delete `4891`, NIP-09 delete request | Принимать уже определённые форматы. Зафиксировать оставшееся: durable tombstones, Vault merge, local-only hide, недоступная эпоха admin, отношение к client timestamps и возможному resurrection. Старый клиент может сохранить копию. [App payload][payload], [MDK intent][intent], [Moderation][moderation], [NIP-09][nip09] |
| **10 Delivery and Read Receipts** | NIP-01 `OK` и MDK outbox, draft own-device synced read position | Одна галочка после подходящего ACK, глаз только после encrypted receipt адресата, часы при pending, ошибка после terminal/retry policy. Отсутствие capability оставляет глаз выключенным. Утвердить семантику read в группах. [NIP-01][nip01], [Account sync][sync] |
| **11 Public Channels** | Подписанные Nostr записи, NIP-22 comments, NIP-25 reactions | Манифест, роли и полномочия, права владельца, публичный discovery и приватные подписки. Чужой клиент может прочесть стандартно подписанную публичную запись, но может не проверить канальное администрирование. NIP-A4 описывает адресованные публичные сообщения, а не канал. [NIP-22][nip22], [NIP-25][nip25], [NIP-A4][nipa4] |
| **12 Encrypted Channels** | MLS для индивидуального вручения секретов, подходящий AEAD и цифровая подпись из проверенной библиотеки | Shared ciphertext и отдельный закрытый roster, ротация ключей, политика свежести администратора, reveal/FS/PCS стоимость. При отсутствии capability доступ к закрытому каналу запрещается. [ADR-05](adr.md) |
| **13 Group Permissions** | Marmot admin-policy, возможности группы, draft admin moderation | Права на тип контента, ownership, публичное обнаружение MLS, заявки и отношение к истории. Public discovery не разрешает читать чат без member state. Группа, требующая нового security component, не принимает клиентов без него. [Admin policy][admin], [Marmot joining][joining] |
| **14 Chunked Encrypted Media** | Marmot `encrypted-media.v2` и Blossom endpoints | Внешний клиент может читать стандартный attachment v2. Для segmented manifest, resume upload и 10 ГБ нужна проверка реализации/серверов. Стандартную media v2 использовать где хватает. MDK v0.22.0 лимит native ciphertext — 900 MiB. [Media v2][media], [MDK file transfer][file-transfer] |
| **15 Infrastructure Discovery** | NIP-11/65/66, relay hints, HTTPS | Подписанный список собственных/сторонних endpoints, operational fallback, expiry/checkpoint, политика отказа от bootstrap и proxy no-downgrade. Самоподписанный relay hint не переопределяет политику. [NIP-11][nip11], [NIP-65][nip65], [NIP-66][nip66] |
| **16 Account Settings Sync** | Draft account-sync `475`/`476` для read/pin/mute/archive/invite | Спецификация draft оставляет черновик и порядок закреплений локальными. Iskra требует sync черновиков, ручного порядка закреплённых, папок, настроек и непрочитанного, без позиции прокрутки. Неподдерживаемые настройки остаются локальными на чужом клиенте. [Small state][sync], [кандидат IIP‑16](#черновик-iip-16--настройки-аккаунта) |
| **Нативный постквантовый профиль**, номер открыт | RFC 9420, проекты IETF по MLS/HPKE, стандартные реле Nostr | Отдельный профиль с утверждённым набором и Root/Device-полномочиями, проверяемые capability и миграция. Стандартные клиенты без этих возможностей не входят в нативную группу. [Черновик IIP](cryptography.md#черновик-iip--нативный-профиль-marmot) |
| **17 Anonymous Channel Interactions** | NIP-25/45 для обычных публичных реакций/подсчётов | Подписанные реакции показывают public key, counts зависят от видимости данных на реле. Нужна отдельная модель наблюдателя и abuse, нельзя выводить анонимность из скрытого UI. Пока capability не доказана, личность подписчика не публикуется для счётчика. [NIP-25][nip25], [NIP-45][nip45] |

## Черновик IIP-16 — настройки аккаунта

Кандидат описывает реализованный нативный профиль. Выделенная группа MLS принадлежит одному Root и содержит только его действующие Device. При назначении проверяются назначение группы, отсутствие истории обычного чата и локальный лист. При обмене проверяются владелец, точная группа, эпоха и её криптографическая привязка. Чужой Root или отозванный участник останавливает обмен до канонического изменения состава. Поля `device` для новых изменений берутся из аутентифицированного MLS-отправителя. [Ядро](../../IskraX/crates/iskra-core/src/organization_sync.rs).

Открытые байты перед шифрованием MLS представляют компактный JSON UTF-8 длиной до 96 КиБ. Порядок верхних полей `version`, `purpose`, `anchor`, `counter`, `change`. Версия равна `1`, назначение `account_organization`, поля `anchor` идут в порядке `room`, `owner`. Двоичные идентификаторы кодируются массивами из 32 значений `0`–`255`. Счётчик — положительное целое `u64`. Изменение начинается с `kind`, остальные поля идут в указанном порядке.

| `kind` | Остальные поля |
|---|---|
| `folder` | `id`, `name` (строка до 256 байт UTF-8 или `null`) |
| `folder_room` | `folder`, `room`, `present` |
| `favorite` | `room`, `message`, `present` |
| `draft` | `room`, `text` (строка до 16 КиБ UTF-8 или `null`) |
| `archive` | `room`, `archived` |
| `ordered_pins` | `rooms` (упорядоченный список уникальных ID) |
| `manual_unread` | `room`, `unread` |
| `read_anchor` | `room`, `message` (ID или `null`) |

Версии сравниваются лексикографически по логическому счётчику, признаку очистки, ID действительного отправителя и SHA‑256 канонических байтов. При равном счётчике очистка имеет приоритет. Tombstone папки имеет приоритет независимо от счётчика, её ID больше нельзя использовать. Порядок закреплений обновляется целиком. Ссылки на ещё не полученные сообщения хранятся до проверки локальной истории. Приём не отправляет квитанцию прочтения. SDK сохраняет результат с состоянием MLS и защитой от дублей в одной транзакции. Подтверждение реле относится к отправке конкретного внешнего события. [Хранилище](../../IskraX/crates/iskra-sdk/src/organization_sync_store.rs) · [Маршрут](../../IskraX/crates/iskra-sdk/src/organization_sync_transport.rs).

Для обоих векторов `anchor.room` заполнен байтами `1`, `anchor.owner` байтами `2`, `change.room` байтами `3`. `counter` равен `7`, `kind` равен `draft`. JSON создаётся без пробелов между полями, без ASCII-экранирования букв и без завершающего перевода строки. Перевод строки внутри `text` кодируется парой `\n`.

| `text` | Длина | SHA‑256 |
|---|---:|---|
| `"Привет\n"` | 339 | `784d2408088285a538bae0f7b241e50fd66e7266afd5605c81ab4978b8486f3c` |
| `null` | 327 | `b5a89dab6b0284028d692c9c64b87f8e71ff5ca94daccdf652ceec6ba1d6ac98` |

Запрошенный начальный снимок передаёт значения и исходные версии в зашифрованном кадре `account_organization_snapshot` до 32 КиБ. Кадр связывает точное устройство, эпоху и запрос из подтверждённого Welcome. Действующий отправитель поручается за переданные версии, включая tombstones. Получатель проверяет формат и заново вычисляет хеш каждой записи. В локальном прототипе вступление, начальный снимок и расходование приглашения фиксируются вместе. Запрос истекает максимум через 120 секунд. Для клиентской доставки нужно подтвердить свежесть эпохи в момент принятия, независимо от срока запроса. Для больших снимков предстоит определить разбиение и атомарную проверку целого. [Формат снимка](../../IskraX/crates/iskra-core/src/organization_snapshot.rs) · [Привязка Welcome](../../IskraX/crates/iskra-sdk/src/native_settings_bootstrap.rs).

## Стенд публичного канала

Нативный SDK проверяет экспериментальный тип события `9108` на локальном WSS-релее. Внешнее событие имеет стандартные `id`, `pubkey`, `created_at` и `sig` Nostr и единственный тег `[["g", "<channel-id в нижнем регистре hex>"]]`. Реле получает открытый текст. `content` содержит JSON-объект `{"version":1,"candidate":{"proof":<SignedPublication>,"text":"<UTF-8>"},"endorsement":<PublicationEndorsement>}`. Для удаления `text` пуст, цель передаётся в подписанном `proof.body.action`. Остальные публикации содержат до 16 КиБ UTF-8. Подпись внешнего события защищает доставку и даёт стабильный идентификатор для повторов. Роль автора определяется по гибридной подписи внутри записи. [NIP-01][nip01], [реестр видов Nostr](https://github.com/nostr-protocol/registry-of-kinds/blob/master/schema.yaml).

Публичный канал начинается с отдельной операции `public_genesis`. Его идентификатор вычисляется как SHA-256 от `Iskra X account v1\0`, `public-channel-id\0` и компактного JSON-массива `[owner,nonce]`. `proof.body.ciphertext_hash` в этом режиме содержит SHA-256 обычных UTF-8 байтов текста. `SignedPublication` подписывает поля операции в порядке SDK с доменом `channel-publication`, идентификатор публикации использует тот же объект и домен `channel-post-id`. Владелец подписывает `[checkpoint,post-id]` в домене `channel-accepted-publication`. Данные подписчика и ключ контента в открытой записи отсутствуют.

Получатель сверяет цепочку манифеста с точной контрольной точкой, которую подтвердил вне истории реле. Локальная точка допуска движется только вперёд по той же подписанной ветви. Проверяемый конфликт блокирует приём новых записей, а локальные удаления переживают перезапуск. После смены точки допуска неизвестные записи со старой вершиной отклоняются. История, уже принятая до смены, остаётся в локальном кеше.

На том же стенде владелец может опубликовать манифест в `content` как `{"version":1,"manifest":<Manifest>}` объёмом до 128 КиБ. Единственный тег `g` для такой записи содержит SHA-256 от домена `Iskra X public channel manifest locator v1\0`, 32 байт идентификатора канала, восьми байт номера версии в порядке big-endian и 32 байт хеша вершины. Получатель берёт эту тройку из отдельно проверенного источника, запрашивает точный адрес и проверяет цепочку гибридных подписей. Стенд отклоняет старый подписанный манифест, даже если на реле он опубликован с требуемым тегом и более поздней датой. Закреплённая точка переживает перезапуск.

До публичной регистрации формата остаются открыты обнаружение и независимое подтверждение актуальной вершины, правила чтения исторических записей, проверка кодирования между реализациями, комментарии и интеграция с приложением. NIP-28 описывает открытые сообщения канала, а NIP-09 описывает запросы удаления публикаций от соответствующего ключа Nostr. Для проверки полномочий в этом стенде используются подписанный манифест и подпись владельца конкретной записи. [NIP-28](https://github.com/nostr-protocol/nips/blob/master/28.md), [NIP-09][nip09].

## Контракт проверки

Внешний прогон фиксирует версию SDK и независимого клиента, профиль и реле, обе стороны обнаружения и обмена, `KeyPackage → Welcome → MLS receive`, стабильный идентификатор сообщения и результаты без секретов. Проверить явное согласие и отметку о классическом режиме. Текст, офлайн-доставку и дополнительные медиа фиксировать отдельно.

Нативный прогон проверяет общие векторы на всех официальных платформах, отсутствие автоматической повторной отправки в классическом профиле, вход клиента без обязательной capability, повреждение согласования, отозванный набор и зависшее объявление. Безопасно игнорировать можно неизвестные опциональные прикладные события. Ошибка обязательной проверки защищённого режима останавливает действие. [Marmot conformance][conformance], [Marmot payload][payload]

[proof]: https://github.com/marmot-protocol/marmot/blob/11309eee7f3c9cc8eaa9d742ea220dd345d39871/app-components/account-identity-proof-v2.md
[binding]: https://github.com/marmot-protocol/marmot/blob/11309eee7f3c9cc8eaa9d742ea220dd345d39871/transports/nostr.md
[payload]: https://github.com/marmot-protocol/marmot/blob/11309eee7f3c9cc8eaa9d742ea220dd345d39871/foundation/application-messages.md
[identity]: https://github.com/marmot-protocol/marmot/blob/11309eee7f3c9cc8eaa9d742ea220dd345d39871/foundation/identity.md
[conformance]: https://github.com/marmot-protocol/marmot/blob/11309eee7f3c9cc8eaa9d742ea220dd345d39871/foundation/conformance.md
[convergence]: https://github.com/marmot-protocol/marmot/blob/11309eee7f3c9cc8eaa9d742ea220dd345d39871/protocol-core/convergence.md
[durability]: https://github.com/marmot-protocol/marmot/blob/11309eee7f3c9cc8eaa9d742ea220dd345d39871/protocol-core/durability.md
[sync]: https://github.com/marmot-protocol/marmot/blob/11309eee7f3c9cc8eaa9d742ea220dd345d39871/features/account-sync.md
[media]: https://github.com/marmot-protocol/marmot/blob/11309eee7f3c9cc8eaa9d742ea220dd345d39871/features/encrypted-media.md
[blossom]: https://github.com/hzrd149/blossom/tree/72ccc5dcce26489ee12dc88c47216a6ebbbb2d07
[push]: https://github.com/marmot-protocol/marmot/blob/11309eee7f3c9cc8eaa9d742ea220dd345d39871/features/push-notifications.md
[transponder]: https://github.com/marmot-protocol/transponder/tree/7be9649a9913c8f554ac52f9e6a3dc73ba5b643c
[devices]: https://github.com/marmot-protocol/marmot/blob/11309eee7f3c9cc8eaa9d742ea220dd345d39871/features/device-group.md
[account-devices]: https://github.com/marmot-protocol/marmot/blob/11309eee7f3c9cc8eaa9d742ea220dd345d39871/app-components/account-devices-v1.md
[pairing]: https://github.com/marmot-protocol/marmot/blob/11309eee7f3c9cc8eaa9d742ea220dd345d39871/features/device-pairing.md
[moderation]: https://github.com/marmot-protocol/marmot/blob/11309eee7f3c9cc8eaa9d742ea220dd345d39871/features/content-moderation.md
[admin]: https://github.com/marmot-protocol/marmot/blob/11309eee7f3c9cc8eaa9d742ea220dd345d39871/app-components/admin-policy-v1.md
[joining]: https://github.com/marmot-protocol/marmot/blob/11309eee7f3c9cc8eaa9d742ea220dd345d39871/protocol-core/joining.md
[intent]: https://github.com/marmot-protocol/mdk/blob/v0.22.0/crates/marmot-app/src/messages/intents.rs
[file-transfer]: https://github.com/marmot-protocol/mdk/blob/v0.22.0/crates/marmot-app/src/media/file_transfer.rs
[nip01]: https://github.com/nostr-protocol/nips/blob/7b2b4633a305db26e8356bb5454a6c190ad6083e/01.md
[nip05]: https://github.com/nostr-protocol/nips/blob/7b2b4633a305db26e8356bb5454a6c190ad6083e/05.md
[nip09]: https://github.com/nostr-protocol/nips/blob/7b2b4633a305db26e8356bb5454a6c190ad6083e/09.md
[nip11]: https://github.com/nostr-protocol/nips/blob/7b2b4633a305db26e8356bb5454a6c190ad6083e/11.md
[nip22]: https://github.com/nostr-protocol/nips/blob/7b2b4633a305db26e8356bb5454a6c190ad6083e/22.md
[nip24]: https://github.com/nostr-protocol/nips/blob/7b2b4633a305db26e8356bb5454a6c190ad6083e/24.md
[nip25]: https://github.com/nostr-protocol/nips/blob/7b2b4633a305db26e8356bb5454a6c190ad6083e/25.md
[nip40]: https://github.com/nostr-protocol/nips/blob/7b2b4633a305db26e8356bb5454a6c190ad6083e/40.md
[nip45]: https://github.com/nostr-protocol/nips/blob/7b2b4633a305db26e8356bb5454a6c190ad6083e/45.md
[nip65]: https://github.com/nostr-protocol/nips/blob/7b2b4633a305db26e8356bb5454a6c190ad6083e/65.md
[nip66]: https://github.com/nostr-protocol/nips/blob/7b2b4633a305db26e8356bb5454a6c190ad6083e/66.md
[nipa4]: https://github.com/nostr-protocol/nips/blob/7b2b4633a305db26e8356bb5454a6c190ad6083e/A4.md
