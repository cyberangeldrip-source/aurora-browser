# Списки сетевой защиты

- [RU AdList](https://easylist-downloads.adblockplus.org/ruadlist.txt), версия 202612112342, дополняет EasyList региональными правилами. Авторы Lain_13, dimisa и участники RU AdList, [CC BY 3.0](https://creativecommons.org/licenses/by/3.0/). Исходный заголовок и сведения об авторстве сохранены в [ruadlist.txt](ruadlist.txt).

- `standard.hosts` — снимок [Anudeep’s Blacklist](https://github.com/anudeepND/blacklist/blob/5179d7e164f3ec5b7ebb368071303fadc53e59e8/adservers.txt), [лицензия MIT](standard.LICENSE).
- `strict.hosts` — снимок [anti-AD](https://github.com/privacy-protection-tools/anti-AD/blob/3c730d21fb1e88f810c6c481f34300bbd2e06891/anti-ad-domains.txt), [лицензия MIT](strict.LICENSE). Дополняет оба режима. В строгом режиме доменные правила применяются также к источникам самого сайта.
- `easylist.txt` и `easyprivacy.txt` — снимки от 6 декабря 2026 года. Авторы EasyList, [CC BY-SA 3.0](https://creativecommons.org/licenses/by-sa/3.0/). [Лицензирование EasyList](https://easylist.to/pages/licence.html). Aurora проверяет эти правила через [adblock-rust](https://github.com/brave/adblock-rust) (MPL-2.0).
- `aurora.txt` содержит дополнительные правила для рекламных URL и ресурсов телеметрии. `telemetry.domains` дополняет блокировку выделенных рекламных и измерительных хостов. `strict-extra.domains` применяется в строгом режиме к отдельным платформам согласия, чатов и аналитики, которые могут использоваться для работы сайта.

Списки поставляются с приложением и обновляются выпуском Aurora. Лицензии доступны во встроенных ресурсах Aurora по путям `/res/filter-standard-license` и `/res/filter-strict-license`.
