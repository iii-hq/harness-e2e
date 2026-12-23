"""The cases of the logs area: programs, the lines pushed through them and searches over what they left.

No line may hold a date with a time and no year, and no program may read a clock, a time zone's data, the host or
a random number: the answer to such a case would change with the day or the machine.
"""
import re
from datetime import datetime, timedelta, timezone

from lk_cases_kit import step

COUNT = (100, 10)  # hidden cases, public cases
ORACLE = "logs"
COMPARE = {"lookout::set_pipeline": "exact", "lookout::push_lines": "json-canonical",
           "lookout::search_lines": "json-canonical"}

WORDS = ("payment", "refund", "cart", "retry", "ledger", "queue", "worker", "token", "cache", "shard", "batch", "lease")
FIELDS = ("owner", "zone", "tenant", "phase", "origin", "stage", "kind", "unit", "area", "lane", "tier", "team")
HOSTS = ("web-1", "db-02.example.com", "edge", "10.0.0.7", "api.internal", "node7")
APPS = ("checkout", "su", "nginx", "cron-runner", "auth_svc", "kernel")
LEVELS = ("ERROR", "WARN", "INFO", "debug", "Critical", "notice")
MONTHS = ("Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec")
STREAMS = ("app", "web.access", "db-1", "Audit", "sys_log", "edge", "9")

# An item is a program, its lines, and what a search of its events asks for. `fill` replaces each `<name>`: one in
# capitals has the same value in the whole item, one in small letters a new value each time.
GROK = (
    ('. |= parse_grok!(.message, "%{TIMESTAMP_ISO8601:at} %{LOGLEVEL:level} %{GREEDYDATA:<F>}")',
     ("<iso> ERROR <w> took <n> ms", "<iso> loud <w>", "note <iso> warning <w>: <n>", "ERROR <w>", "<iso> INFO "),
     {"level": "ERROR"}),
    ('. = parse_grok!(.message, "%{COMBINEDAPACHELOG}")',
     ('<ip> - <w> [<httpd>] "GET /<w>?id=<n> HTTP/1.1" <status> <n> "-" "curl/8.<d>"',
      '<ip> - - [<httpd>] "POST /<w> HTTP/2.0" 404 - "https://<host>/<w>" "Mozilla/5.0 (X11; Linux x86_64)"',
      '<ip> - - [<httpd>] "<w>" 400 <n> "-" "-"', '<ip> - - [<httpd>] "GET /<w>" 200 <n>'), {"response": "404"}),
    ('. |= parse_grok!(.message, "%{IP:<F>}(?::%{POSINT:port})? %{WORD:<G>}")',
     ("<ip>:<n> <w>", "<ip> <w>", "2001:db8::<d> <w>", "from <ip>:443 <w> <w>", "300.1.2.3 <w>", "::1 <w>"),
     {"port": "443"}),
    ('. |= parse_grok!(.message, "%{WORD:<F>} %{WORD:<F>} %{WORD}")',
     ("<w> <w> <w>", "<w>-<w> <w> <w>", "<w> <w>", "é <w> <w> <w>"), {"<F>": "cart"}),
    ('. |= parse_grok!(.message, "%{NUMBER:<F>:int} %{NUMBER:<G>:float}")',
     ("7 <d>.5", "-<n> +<d>", "v<n> <n>", "<n>.<d> .5", "1e<d> <d>", "<d>.<d>.<d> <n>"), {"<F>": "7"}),
    (". |= parse_grok!(.message, s'%{TICKET:<F>=[A-Z]+-\\d+} %{DATA:<G>}$')",
     ("OPS-<n> <w> <w>", "see OPS-<n> ", "ops-<n> <w>", "A-<d> B-<d>"), None),
    (". = parse_grok!(.message, s'^%{WORD:<F>}(?: %{INT:<G>})?$')",
     ("<w> <n>", "<w>", "<w> <w>", "<w> -<n>", "<w>  <n>", " <w>"), None),
    ('. |= parse_grok!(.message, "%{URI:<F>}")',
     ("GET https://<host>:<n>/<w>?q=<n>&r=<w>#top", "see ftp://<w>:<w>@<ip>/<w>", "http://<host>:8080", "/<w>/<w>"),
     {"port": "8080"}),
    ('. = parse_grok!(.message, "%{SYSLOGBASE2} %{GREEDYDATA:<F>}")',
     ("<iso> web1 <app>[<n>]: <w> <n>", "<iso> <ip> <app>: <w>", "<iso> <w>"), {"program": "su"}),
    ('.<F> = parse_grok(.message, "%{UUID:id}|%{EMAILADDRESS:mail}|%{MAC:mac}") ?? {"id": "none"}',
     ("id <uuid>", "from <w>@<host>", "at 00:1B:44:11:3A:B<d>", "<w> <n>", "<uuid> <w>@example.com"), None),
    ('. |= parse_grok!(.message, "%{QS:<F>} %{NOTSPACE:<G>}")',
     ('"<w> <w>" <n>', "'<w>' <w>", 'said "a \\"<w>\\" b" <n>, <w>', '"" <w>', '"<w> <n>'), None),
    ('parsed, err = parse_grok(.message, "%{INT:<F>}%{SPACE}%{PATH:<G>}")\n'
     'if err != null { .<F> = "none" } else { . |= parsed }',
     ("<n> /var/log/<w>.log", "a<n>b /tmp", "<n> C:\\\\<w>\\\\<w>", "<w>", "<n>/<w>/<w>"), {"<F>": "none"}),
    ('. |= parse_grok!(.message, "%{HTTPDATE:when}")\n.when = parse_timestamp!(.when, "%d/%b/%Y:%H:%M:%S %z")',
     ("[<httpd>] <w>", "<w> <httpd>", "<iso>", "31/Feb/2026:10:00:00 +0000"), None),
    ('if match(string!(.message), r\'^\\{\') { . = {"<F>": "json"} } else {\n'
     '  . |= parse_grok!(.message, "(?i)%{WORD:<F>}=(?<raw>\\\\d+) %{DATA:<G>}(?:;|$)")\n}',
     ("<w>=<n> <w>; <w>", '{"<w>": <n>}', "<w>=<w>", "<w>=<n> ", "<w> <w>=<n> <w>"), {"<F>": "json"}))

SYSLOG = (
    (". = parse_syslog!(.message)", {"appname": "su"}),
    (". |= parse_syslog!(string!(.message))", {"severity": "crit"}),
    (". = parse_syslog!(.message)\n.<F> = to_syslog_severity!(.severity) + to_syslog_facility_code!(.facility) * 8",
     {"severity": "err"}),
    ('parsed, err = parse_syslog(.message)\nif err != null { .<F> = "plain" } else { . = merge(., parsed) }',
     {"<F>": "plain"}),
    (". = parse_syslog!(.message)\n.<F> = to_unix_timestamp(timestamp!(.timestamp), unit: \"milliseconds\")",
     {"version": 1}),
    ('s = parse_syslog!(.message)\n. = {"<F>": s.procid, "<G>": s.appname, "host": s.hostname || "none"}',
     {"host": "none"}))
SYSLOG_LINES = (
    '<<pri>>1 <iso> <host> <app> <n> ID<d> [ctx@32473 region="eu" n="<n>"] <w> failed',
    '<<pri>>1 <iso> <host> <app> <w>.<n> - [a@1 k="<w>"][b@2 k="<n>" z=""] <w>',
    '<<pri>>1 <iso> <host> <app> - - [empty] <w> <w>',
    '<<pri>>1 <iso> <host> <app> <n> - [q@1 say="a \\"<w>\\"" path="c:\\\\<w>" end="[<w>\\]"] <w>',
    '<<pri>>1 <iso> <host> <app> <n> - [q@1 raw="a\\nb\\t<w>"] <w>',
    '<<pri>>1 <iso> <host> <app> <n> - [ctx@32473 region= "<w>"]<w>',
    '<<pri>>1 <iso> <host> <app> <n> - [broken <w>] <w>',
    '<<pri>>1 <iso> <host> <app> <n> - - [<w>] <w>',
    '<<pri>>1 - - - - - -', '<<pri>>1 - <host> <app> 0<n> - - <w>',
    '<<pri>>2 2026-0<d>-1<d>T0<d>:30:00.123456+05:30 <host> <app> -<d> - - <w>: <w>',
    '<200>1 <iso> <host> <app> <n> - - facility out of range', '<999>1 <iso> <host> <app> <n> - - <w>',
    '1 <iso> <host> <app> <n> - - no priority <w>', '  <<pri>>1 <iso> <host> <app> <n> - -   <w>  ',
    '<<pri>>1 <isobad> <host> <app> <n> - - <w>', '<<pri>>1 <iso> <host> <app>',
    '<<pri>>1 <iso> <host> <app> 99999999999 - - <w>',
    '<<pri>><bsd> <host> <app>[<n>]: <w> refused', '<<pri>><bsd> <host> <app>: <w>',
    '<<pri>><bsd> <app>[<n>]: <w>', '<<pri>><bsd> <host> <app>[<w>] <w>', '<bsd> <host> <app>[<n>]: no priority <w>',
    '<<pri>><bsd> <host> <app>[<n>]: [ctx@1 k="<w>"] <w>', '<<pri>><bsd> <host> <app>[<n>]: [<w>] [pid <n>] <w>',
    '<<pri>><bsd>: <w> <w>', '<<pri>> <iso> <host> <app>[<n>]: <w>', '<<pri>>Feb 30 2026 10:20:30 <host> <app>: <w>',
    '<w> <w> <n>', '<<pri>>', '')

FILTERS = ("r'\\d+'", '"us_social_security_number"', '{"type": "us_social_security_number"}', "r'\\b[0-9]{4}\\b'",
           '{"type": "pattern", "patterns": [r\'(?i)token=\\S+\', "<W>"]}', '{"type": "pattern", "patterns": ["."]}',
           "r'[\\w.]+@[\\w.]+'", "r'(\\w+)=(\\w+)'", "r'(?:[0-9]{4}[ -]){3}[0-9]{4}'", "r'\\pL*é\\pL*'")
REDACTORS = (
    None, '"full"', '{"type": "full"}', '{"type": "text", "replacement": "***"}', '"sha2"', '"sha3"',
    '{"type": "text", "replacement": "$1$0"}', '{"type": "text", "replacement": ""}',
    '{"type": "sha2", "variant": "SHA-256", "encoding": "base16"}', '{"type": "sha2", "variant": "SHA-512/224"}',
    '{"type": "sha2", "variant": "SHA-384", "encoding": "base64"}', '{"type": "sha2", "encoding": "hex"}',
    '{"type": "sha3", "variant": "SHA3-224", "encoding": "base16"}', '{"type": "sha3", "variant": "SHA3-256"}')
REDACTED = (
    ".message = redact(string!(.message), <R>)", ". = redact(., <R>)",
    '.<F> = redact({"keep 1234": .message, "deep": [.message, 1234, {"n": "4321"}]}, <R>)',
    '.<F> = redact(split(string!(.message), " "), <R>)',
    '. |= parse_grok!(.message, "%{WORD:<F>} %{GREEDYDATA:<G>}")\n.<G> = redact(string!(.<G>), <R>)')
SECRETS = ("<w> card <card> ssn <ssn>", "<w> ssn=<ssn>, <ssn>", "<w> token=<uuid> user=<n>", "<w> <w>@<host> <n>.<n>",
           "<w> 000-12-1234 666-45-6789 <ssn>", "<w> id x<ssn>y TOKEN=<w>", "<w> café <n> née ١٢٣ <w>",
           "<w> <n>-<n> a=b=c", "<w> [REDACTED] <card>", "<w>")

PARSERS = (
    (". |= parse_key_value!(.message)",
     ('<F>=<w> at="<w> <w>" n=<n>', "<F>=a <F>=b plain <F>=<n>", "<F> = <w>  x=", 'k="a \\"<w>\\"" <w>', ""),
     {"<F>": "cart"}),
    ('. |= parse_key_value!(.message, key_value_delimiter: ":", field_delimiter: ",", accept_standalone_key: false)',
     ('<F>:<w>,n:<n>, at: "<w>, <w>"', "<F>:<w>,<w>", "url:http://<host>:<n>,<F>:1", "<w>"), None),
    ('. |= parse_key_value!(.message, whitespace: "strict")', ("<F>= <w>=<n>", "<F> <w>=<n>", "<F>=<w> n=<n>"), None),
    (".<F> = parse_logfmt!(.message)",
     ('level=info msg="<w> \\"<n>\\"" took=<n>ms ok', "=<w>", '"a b"=<n> c="d', "a=<n>,b=<n>"), None),
    (".<F> = parse_user_agent(string!(.message))", "UA", None),
    ('.<F> = parse_user_agent(string!(.message), mode: "reliable")', "UA", None),
    ('. = parse_user_agent(string!(.message), mode: "enriched")', "UA", None),
    ('.<F> = parse_duration!(.message, unit: "ms")',
     ("1h <n>m", "<d>.5s", "<d>s 250ms", "<n> ms", "-<d>s", "<n>", "<d>S", "2500us", "<d>w", "<d>s,<d>ms", "4s  5ms"),
     {"<F>": 2.5}),
    ('.<F> = parse_bytes!(.message, unit: "KiB")',
     ("<d>MiB", "1.5GiB", "512B", "<d> KiB", "<d>MB", "<n>", "2k", "-1KiB"), {"<F>": 0.5}),
    ('.<F> = parse_bytes!(.message, unit: "kB", base: "10")', ("<d>MB", "500B", "<d>KiB", "0.5GB", "<d>TB"), None),
    (".<F> = parse_csv!(.message)", ('<w>,"<w>, ""<w>""",,<n>', "a; <w>", ' <w> , "<w>" ', "", '"<w>'), None),
    (".<F> = parse_query_string(string!(.message))",
     ("?q=<w>+<w>&n=<n>&n=<n>&flag", "a=%2B<n>&b=%C3%A9&&c==", "", "x[]=<n>&x[]=<w>"), None),
    (".<F> = parse_url!(.message, default_known_ports: true)",
     ("https://<w>:p%40<n>@Example.com/<w>/../b?x=<n>&x=<n>#<w>", "http://[::1]:<n>/", "ftp://<ip>", "/<w>?a=<n>",
      "https://bücher.example/é", "mailto:<w>@example.com"), None),
    (". = parse_common_log!(.message)",
     ('<ip> - <w> [<httpd>] "GET /<w>.gif HTTP/1.0" <status> <n>', '- - - [-] "-" - -',
      '<ip> <w> - [<httpd>] "PUT /<w>" <status> <n>', "<w> <n>"), {"status": 200}),
    ('. |= parse_apache_log!(.message, "error")',
     ("[<httpd>] [core:error] [pid <n>:tid <n>] [client <ip>:<n>] <w> <w>", "[<httpd>] [ssl:warn] [pid <n>] <w>",
      "[<httpd>] <w>"), {"severity": "error"}),
    ('. = parse_nginx_log!(.message, "combined")',
     ('<ip> - <w> [<httpd>] "POST /<w> HTTP/1.1" 404 <n> "http://<host>/<w>" "curl/8.<d>" "2.75"',
      '<ip> - - [<httpd>] "GET / HTTP/1.1" <status> <n> "-" "-"', "<ip> - -"), {"status": 404}),
    (". |= parse_glog!(.message)",
     ("I20260<d>14 14:48:54.411655 <n> main.c++:<d>] <w>", "E20261231 00:00:00.000001 <n> <w>.go:<n>] ", "X2026 <w>"),
     {"level": "info"}),
    (".<F> = parse_int!(.message)\n.<G> = parse_int(.message, 16) ?? null",
     ("0x<d>f", "<n>", "-0b101", "0o17", "<d>.5", "ff", "+<n>"), None),
    (". |= parse_regex!(.message, r'^(?P<<F>>[a-z]+)(?:-(?P<<G>>\\d+))?', numeric_groups: true)",
     ("<w>-<n>", "<w>-7", "<w>", "<w>-x", "<n>-<w>"), {"<G>": "7"}),
    (".<F> = parse_regex_all!(.message, r'(?P<k>\\w+)=(?P<v>\\w*)')",
     ("<w>=<n>, <w>=<w>", "a= b=<n>", "<w>", "ключ=<n>"), None),
    ('.<F> = parse_timestamp!(.message, ["%+", "%d/%b/%Y:%H:%M:%S %z", "%Y-%m-%d %H:%M:%S%.f", "%s"])',
     ("<iso>", "<httpd>", "2026-0<d>-1<d> 10:20:30.5", "2026-02-30 10:20:30", "17<n>00000", "2026-0<d>-01", "<w>"),
     None),
    (".<F> = parse_tokens(string!(.message))", ('<w> "<w> <w>" [<w> <n>] - <n>', '"-" [] <w>', "a  b [c"), None),
    (".<F> = parse_cef!(.message, translate_custom_fields: true)",
     ("CEF:0|Acme|gate|2.<d>|<n>|Denied|5|src=<ip> spt=<n> cs1=<w> cs1Label=Reason msg=a \\= b <w>",
      "<w> CEF:1|A\\|B|p|1|<n>|<w>|High|", "CEF:0|Acme|gate|1"), None),
    (". = parse_influxdb!(.message)",
     ("cpu,host=<w> load=<d>.5,n=<n>i 1790<n>000000000", "cpu ok=true 1790000000000000000", "cpu"), None),
    (".<F> = parse_xml!(.message)",
     ('<a id="<n>"><b><w></b><b><n></b><c/></a>', "<a><n>.5</a>", "<a><w>", "<a><!-- x --><b>true</b> <w> </a>"), None),
    (".<F> = parse_yaml!(.message)", ("{a: <n>, b: [yes, ~, '<n>'], c: <d>.5}", "- <w>\n- 0x1<d>", "a: b: c"), None),
    (".<F> = parse_ruby_hash!(.message)",
     ('{ "a" => <n>, :b => nil, "c" => [true, "<w>"] }', '{ "a" => }', '{"<w>" => { :x => <d>.5 }}'), None),
    (".<F> = parse_aws_vpc_flow_log!(.message)",
     ("2 1234567890<d>0 eni-<n> <ip> <ip> <n> 443 6 <d> <n> 1431280876 1431280934 ACCEPT OK",
      "2 12 eni-<n> - - - - - - - 1431280876 1431280934 - NODATA", "2 12 <w>"), None),
    ('.<F> = ip_subnet!(.message, "/20")\n.<G> = ip_cidr_contains!(["10.0.0.0/8", "2001:db8::/32"], .message)',
     ("<ip>", "10.<d>.200.<d>", "2001:db8::<d>", "10.0.0", "<w>"), {"<G>": True}))
AGENTS = (
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/1<d><d>.0.<n>.0 "
    "Safari/537.36",
    "Mozilla/5.0 (iPhone; CPU iPhone OS 1<d>_4 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/1<d>.4 "
    "Mobile/15E148 Safari/604.1",
    "Mozilla/5.0 (X11; Ubuntu; Linux x86_64; rv:12<d>.0) Gecko/20100101 Firefox/12<d>.0",
    "Mozilla/5.0 (Linux; Android 1<d>; Pixel 7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/12<d>.0.0.0 Mobile "
    "Safari/537.36",
    "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)", "curl/8.<d>.<d>", "-", "<w>/<n>",
    "Mozilla/4.0 (compatible; MSIE <d>.0; Windows NT 5.1; SV1)")

LANGUAGE = (
    ("n = to_int!(.message)\n.<F> = n / 2\n.sum = n + 0.5\n.twice = n * 2\n.rest = mod(n, 3)",
     ("4", "<n>", "-<n>", "<d>.5", "", "0x1<d>", " 7"), {"<F>": 2}),
    ("n = to_int(string!(.message)) ?? 8\n.<F>, .why = 10 / n", ("4", "0", "<w>", "-5", "1"), {"<F>": 1.25}),
    (".<F> = 60 / (to_float(string!(.message)) ?? 0.5) ?? -1", ("8", "0", "-0.25", "<w>", "1e1", "nan"), {"<F>": -1}),
    ('n = strlen(string!(.message))\n.<F> = if n > 7 { "long" } else if n == 0 { null } else { n }\n'
     ".size = length(string!(.message))", ("<w> <w>", "", "ação", "日本語", "<d>"), {"<F>": "long"}),
    ('.tags = split(string!(.message), r\'[, ]+\')\n.<F> = tally(.tags)\n.last = .tags[-1]\n.n = length(unique(.tags))',
     ("<w>,<w>, a a", "a", "", "<w> b,b ,b"), {"n": 1}),
    ('.tags = split(string!(.message), ",", limit: 3)\ntotal = 0\n'
     'for_each(.tags) -> |i, tag| { total = total + i * strlen(tag) }\n.<F> = total',
     ("<w>,<w>,<w>,<w>", "a,,b", "", "é,é"), {"<F>": 0}),
    ('.<F> = map_values({"a": .message, "b": [1, "x"]}, recursive: true) -> |v| '
     '{ if is_string(v) { upcase(string!(v)) } else { v } }\n.<G> = filter(split(string!(.message), " ")) -> |i, w| '
     '{ i > 0 && w != "" }', ("<w> <w> <n>", "ß straße", " a  b"), None),
    ('."a.b" = .message\n.a.c[2] = "x"\n.a.c[-1] = "y"\n.<F> = exists(.a.b)\n.missing = .nothing.here',
     ("<w>", "<n>"), {"a.b": "cart"}),
    ('%<F> = del(.message)\n.<F> = %<F>\n.<G> = %other\n.kept = exists(.message)', ("<w>", ""), {"kept": False}),
    ('.<F> = .none || "a"\n.<G> = .message == null && true\n.c = false || .message\n'
     '.d = !exists(.none) && .message == "<W>"',
     ("<W>", "<w> <n>"), {"d": True}),
    ('. = merge({"a": {"x": 1}, "m": .message}, {"a": {"y": 2}}, deep: true)\n.<F> = flatten(.)\n'
     '.<G> = unflatten({"p.q": 1, "p.r": .m}) | {"p": 2}', ("<w>", "<n>"), {"m": "retry"}),
    ('.<F> = compact({"a": "", "b": [], "c": .message, "d": {"e": null}, "f": "-"}, nullish: true)',
     ("-", " ", "<w>", ""), None),
    ("text = string!(.message)\n.<F> = truncate(text, 5, suffix: \"…\")\n.<G> = slice!(text, 1, -1)\n"
     ".up = upcase(text)",
     ("<w> <w>", "éclair né", "ab", "a"), None),
    ("name = string!(.message)\n.<F> = \"to {{ name }}, \\{{ name \\}}\"\n.<G> = \"ab\" * strlen(name)\n"
     ".c = name + null",
     ("<w>", "", "{{ name }}"), None),
    ('text = string!(.message)\n.<F> = [camelcase(text), snakecase(text), kebabcase(text), pascalcase(text), '
     'screamingsnakecase(text)]', ("<w>_<w>-id", "HTTPServer<d>Name", "<w> <W>"), None),
    ('.<F> = to_unix_timestamp(timestamp!(.timestamp))\n'
     '.<G> = format_timestamp!(.timestamp, "%d %b %Y %H:%M:%S%.3f %z")\n'
     ".late = timestamp!(.timestamp) > t'2026-06-15T00:00:00Z'", ("<w>",), {"late": True}),
    ("n = to_int!(.message)\n.<F> = from_unix_timestamp!(n, unit: \"milliseconds\")\n"
     ".<G> = from_unix_timestamp!(n, unit: \"microseconds\")\n.c = from_unix_timestamp!(n, unit: \"nanoseconds\")",
     ("17<n>00000", "1790000000250", "0", "-1", "<w>"), None),
    (".<F> = sha2(string!(.message))\n.<G> = md5(string!(.message))\n"
     '.c = encode_base64(hmac(string!(.message), "<W>"))\n.d = crc(string!(.message))', ("<w> <n>", "", "é"), None),
    ('.<F> = decode_base64!(.message)\n.<G> = encode_base16(string!(.message))',
     ("cGF5bWVudA==", "/w==", "w6k=", "YWL/", "a", "<w>"), {"<F>": "é"}),
    ('.<F> = encode_logfmt({"b": .message, "a": {"c": 1.5, "t": true}, "z": null}, ["z"])\n'
     '.<G> = encode_json({"b": .message, "a": [1, 2.0, null]})', ("<w> <w>", 'a "<w>"', "x=y", ""), None),
    ('parsed = object(parse_json(.message) ?? {}) ?? {"bad": true}\n.<F> = keys(parsed)\n.<G> = values(parsed)\n'
     '.n = int(parsed.n) ?? float(parsed.n) ?? -1', ('{"b": 1, "a": "<w>", "n": <n>}', "[1]", '{"n": 2.5}', "<w>"),
     {"n": 2.5}),
    ("x = float!(parse_json!(.message))\n.<F> = [round(x), floor(x), ceil(x), round(x, precision: 1)]\n"
     '.<G> = format_number(x, 2, decimal_separator: ",", grouping_separator: ".")\n.c = to_int(x)',
     ("<n>.5", "-2.5", "-1.75", "1234567.25", "3", '"3.5"'), None),
    (".<F> = r'\\d+(?i)x'\n.<G> = replace(string!(.message), r'(?P<a>\\w+)-(\\w+)', \"$2 ${a} $$\")\n"
     '.c = match_any(string!(.message), [r\'^<W>\', r\'\\d$\'])', ("<w>-<w>", "<W>", "a-b-c <n>"), {"c": True}),
    ('.<F> = replace_with(string!(.message), r\'\\b(\\w)(\\w*)\') -> |m| { upcase(string!(m.captures[0])) + '
     'string!(m.captures[1]) }\n.<G> = to_bool(.message) ?? "neither"', ("<w> <w>", "yes", "F", "0", "TRUE"),
     {"<G>": True}))

OUTCOMES = (
    ('if contains(string!(.message), "<W>") { abort }\n.<F> = upcase(string!(.message))',
     ("a <W> b", "<w> <n>", "", "ready"), {"<F>": "READY"}),
    (".<F> = to_int!(.message)", ("<n>", "<w>", "7", "-7", "7.0"), {"<F>": 7}),
    ('if starts_with(string!(.message), "<W>") { return "left" }\n.<F> = "after"',
     ("<W> <n>", "<w> <n>", "x<W>"), {"<F>": "after"}),
    ('.<F> = split(string!(.message), ":")\nif .<F>[1] == null { abort "no parts" }\n.<G> = .<F>[1]',
     ("a:<w>", "<w>", ":", "a:b:<n>"), {"<G>": "b"}),
    ('.<F> = .timestamp\n.timestamp = "gone"\nif .message == "" { abort }', ("<w>", "", " "), {"timestamp": "gone"}),
    ('if .message == "<W>" { . = {} } else { del(.timestamp) }', ("<W>", "<w>", "<w> <w>"), None),
    ('.<F> = parse_json!(.message)\nif .<F>.skip == true { abort }\n.<G> = string!(.<F>.name)',
     ('{"name": "<w>"}', '{"skip": true}', '{"name": <n>}', "[1]", '{"name": "a", "skip": "true"}'), {"<G>": "a"}),
    ('. = parse_json!(.message)', ('[{"a": <n>}, 2]', '"<w>"', "null", '{"a": {"b": 1.50}}', "{", "true", "[]"), None),
    ('.<F> = "<W>"\nn = to_int!(.message)\nif n < 5 { abort }\n.<G> = n >= 7', ("3", "7", "<w>", "5"), {"<G>": True}),
    ('.<F> = strlen(string!(.message))\nassert!(.<F> != 3, "three")', ("abc", "abcd", "<w>", ""), {"<F>": 4}))

VERDICTS = (
    "upcase(.message)", ".a = upcase(string!(.message))", ".a = upcase!(.message)", '.a = upcase!("x")',
    '.message = string!(.message)\n.a = upcase(.message)', '.a = upcase(string(.message) ?? "none")',
    '.a = upcase("x") ?? "y"', ".a = 4 / 2", ".a = 4 / 0", ".a = .n / 2", ".a = .n / 2 ?? 0", ".a, err = 4 / 2",
    ".a, err = .n / 2", '.a = 1 + "x"', ".a = 1 + null", '.a = "x" + null', "x = 1\n.a = x", ".a = x", "1",
    "if .debug { abort }", "if .debug == true { abort }", "if true { z = 1 }\n.a = z", "if (1 == 1) { .a = 1 }",
    '.a = if .n == 1 { "one" }', '.a = shout("x")', '.a = upcase("x", "y")', ".a = upcase()", '.a = upcase(text: "x")',
    '.a = parse_grok!(.message, "%{NOPE:x}")', ".a = parse_grok!(.message, .pattern)",
    ".a = parse_grok!(.message, s'(?=%{WORD:x})')", ".a = parse_grok!(.message, \"%{WORD:x\")",
    '.a = parse_grok(.message, "%{WORD:x}")', ".a = parse_regex!(.message, r'(')",
    ".a = parse_regex!(.message, r'(?<n>\\w+)')", ".a = parse_regex!(.message, r'(?=x)')",
    ".a = redact(string!(.message), filters: [.pattern])", '.a = redact(string!(.message), filters: ["phone"])',
    ".a = redact(string!(.message), filters: [r'\\d'], redactor: {\"type\": \"sha2\", \"variant\": \"MD5\"})",
    ".a = redact(string!(.message), filters: [r'\\d'], redactor: \"text\")", ".a = redact(.message, filters: [r'\\d'])",
    ".a = redact!(.message, filters: [r'\\d'])", '.a = redact("x 1", filters: ["\\d"])',
    '. = redact(., filters: [{"type": "pattern"}])', "abort .message", 'abort "no"', "return", "return .message",
    "break", "for_each([1]) -> |i| { i }", "for_each([1, 2]) -> |i, v| { .a = v }", "for_each(.tags) -> |i, v| { v }",
    "for_each([1])", '.a = upcase("x") -> |v| { v }', ".a = 1 < 2 < 3", ".a = !.ok", ".a = !true", ". = 5",
    '.a = {"k": 1,}', ".a = [1, 2", ".a = 'x'", '.a = "\\d"', ".a = s'\\d'", ".a = t'2026-13-01T00:00:00Z'",
    ".a = t'2026-01-01T00:00:00Z'", ".a = 1 +", "loop = 1", ".loop = 1", ".a-b = 1", '."a-b" = 1',
    '. |= {"a": 1}', '.message |= {"a": 1}', ". |= parse_json!(.message)", ". |= object!(parse_json!(.message))",
    ". |= parse_syslog(.message)", ". |= parse_key_value!(.message)", '.a = to_int("5")', ".a = to_int(5)",
    ".a = to_string(.message)", ".a = to_string(5)", ".a = length(.message)", '.a = length("abc")', "# nothing",
    '.a = sha2("x", variant: "SHA-1")', '.a = parse_duration!("5s", "s")', ".a = parse_duration!(5, \"s\")",
    '.a = parse_user_agent("x", mode: "quick")', '.a = "{{ missing }}"', "%a = 1\n.a = %a", 'del("x")',
    ".a = 99999999999999999999", ".a = 1_000", ".a = .message > 1", ".a = 2 > 1.5", ". = {}\n.a = .b\n.c = upcase(.b)")
REJECTED = (
    ".seen = now()", ".id = uuid_v4()", ".id = uuid_v7()", ".n = random_int(0, 9)", ".n = random_float(0.0, 1.0)",
    ".n = random_bool()", ".n = encode_base16(random_bytes(8))", '.n = get_env_var!("HOME")', ".n = get_hostname!()",
    ".n = get_timezone_name!()", ".n = parse_klog!(.message)", ".n = parse_linux_authorization!(.message)",
    '.n = parse_groks!(.message, patterns: ["%{word:x}"])', '.n = parse_etld!("a.example.com")',
    '.n = encode_proto!({"a": 1}, "a.desc", "a.A")', '.n = parse_proto!(.message, "a.desc", "a.A")',
    '.n = validate_json_schema!(.message, "a.json")', '.n = dns_lookup!("localhost")', '.n = reverse_dns!("127.0.0.1")',
    '.n = http_request!("http://127.0.0.1:9/")', ". = {")
KEEPING = ('.<F> = "<W>"', ".<F> = strlen(string!(.message))", ".<F> = upcase(string!(.message))", ".<F> = [.message]",
           'if .message == "7" { abort }\n.<F> = .timestamp')

EVENTS = ('{"level": "ERROR", "status": 200, "ok": true}', '{"level": "error", "status": "200", "ok": "true"}',
          '{"level": "ERROR", "status": 200.0, "ok": 1}', '{"level": "WARN", "a.b": 1, "ok": false}',
          '{"level": "WARN", "a": {"b": 1}, "status": 2.5}', '{"level": null, "status": -1, "ok": null}',
          '["level", "ERROR"]', '{"level": ["ERROR"], "status": 0}', '{"level": "", "ok": false, "status": 0.0}',
          '{"level": "ERROR", "a.b": 1.0, "status": 404}', '{"Level": "ERROR", "n": 1}', '"ERROR"')
WHERES = ({"level": "ERROR"}, {"status": 200}, {"status": 200.0, "level": "ERROR"}, {"status": "200"}, {"ok": True},
          {"ok": False}, {"a.b": 1}, {"level": ""}, {"status": 0}, {"ok": 1}, {"status": 2.5}, {},
          {"level": "WARN", "ok": False}, {"missing": "x"}, {"0": "level"}, {"n": 0})
REFUSED = (  # function by function: what breaks a good request; None takes the field away
    (("set_pipeline", {"program": ""}), ("set_pipeline", {"program": None}), ("set_pipeline", {"program": [". = {}"]}),
     ("set_pipeline", {"stream": "two words"}), ("set_pipeline", {"stream": "x" * 65}),
     ("set_pipeline", {"lang": "default"}), ("set_pipeline", {"stream": None})),
    (("push_lines", {"lines": []}), ("push_lines", {"lines": ["x", 5]}), ("push_lines", {"lines": "x"}),
     ("push_lines", {"lines": ["x"] * 1001}), ("push_lines", {"time": "2026-02-30T10:00:00Z"}),
     ("push_lines", {"time": "2026-03-10T10:00:00"}), ("push_lines", {"time": 1772359200}),
     ("push_lines", {"time": "2026-03-10T10:00:00.1234Z"}), ("push_lines", {"time": None}),
     ("push_lines", {"level": "info"})),
    (("search_lines", {"limit": 0}), ("search_lines", {"limit": 1001}), ("search_lines", {"limit": 1.5}),
     ("search_lines", {"limit": None}), ("search_lines", {"limit": "10"}), ("search_lines", {"where": {"a": None}}),
     ("search_lines", {"where": {"a": [1]}}), ("search_lines", {"where": "a=1"}),
     ("search_lines", {"start": "2026-13-01T00:00:00Z"}), ("search_lines", {"end": "2026-03-10 10:00:00Z"}),
     ("search_lines", {"end": None}), ("search_lines", {"query": "x"})))


def iso(when, offset=0):
    """RFC 3339 with the shortest fraction, in the zone `offset` minutes from UTC."""
    text = (when + timedelta(minutes=offset)).strftime("%Y-%m-%dT%H:%M:%S")
    if when.microsecond:
        text += f".{when.microsecond // 1000:03}".rstrip("0")
    return text + (f"{'-' if offset < 0 else '+'}{abs(offset) // 60:02}:{abs(offset) % 60:02}" if offset else "Z")


def instant(r):
    return datetime(2026, 1, 1, tzinfo=timezone.utc) + timedelta(seconds=r.randrange(365 * 86400),
                                                                 milliseconds=r.choice((0, 0, 0, 500, 250, 7)))


def written(r, when):
    return iso(when, r.choice((0, 0, 0, 60, -180, 330)))


def ssn(r):
    if r.random() < 0.6:
        return "{}{}{}-{}{}-{}{}{}{}".format(r.randint(1, 5), *(r.randint(1, 9) for _ in range(8)))
    return f"{r.randint(0, 999):03}-{r.randint(0, 99):02}-{r.randint(0, 9999):04}"


def token(r, name):
    when = instant(r)
    return {
        "w": lambda: r.choice(WORDS), "n": lambda: str(r.randint(10, 9999)), "d": lambda: str(r.randint(1, 9)),
        "host": lambda: r.choice(HOSTS), "app": lambda: r.choice(APPS), "iso": lambda: iso(when),
        "isobad": lambda: iso(when).replace("T", " "), "pri": lambda: str(r.randint(0, 191)),
        "ip": lambda: ".".join(str(r.randint(1, 254)) for _ in range(4)),
        "status": lambda: r.choice(("200", "302", "503")),
        "httpd": lambda: f"{when.day:02}/{MONTHS[when.month - 1]}/{when:%Y:%H:%M:%S} {r.choice(('+0000', '-0700'))}",
        "bsd": lambda: f"{MONTHS[when.month - 1]} {when.day:{r.choice(('', '2', '02'))}} {when:%Y %H:%M:%S}",
        "uuid": lambda: "-".join(f"{r.getrandbits(4 * n):0{n}x}" for n in (8, 4, 4, 4, 12)),
        "card": lambda: "{:04}-{:04}-{:04}-{:04}".format(*(r.randrange(10000) for _ in range(4))),
        "ssn": lambda: ssn(r)}[name]()


def fill(r, names, value):
    """The value with every `<name>` in its strings replaced."""
    if isinstance(value, dict):
        return {fill(r, names, k): fill(r, names, v) for k, v in value.items()}
    if not isinstance(value, str):
        return value
    value = re.sub(r"<([FGW])>", lambda m: names[m[1]], value)
    return re.sub(r"<(w|n|d|host|app|iso|isobad|pri|ip|status|httpd|bsd|uuid|card|ssn)>",
                  lambda m: token(r, m[1]), value)


def names_of(r):
    return dict(zip("FGW", (*r.sample(FIELDS, 2), r.choice(WORDS))))


def program(names, text):
    return re.sub(r"<([FGW])>", lambda m: names[m[1]], text)  # no other `<name>`: `(?P<n>` is one of its own


def search(r, stream, start, end, limit, where=None):
    return step("search_lines", stream=stream, start=written(r, start), end=written(r, end), limit=limit,
                **({} if where is None else {"where": where}))


def through(r, stream, text, lines, where, names):
    """A program, two pushes of its lines, and a search of what it kept."""
    when, later = instant(r), timedelta(seconds=r.randint(1, 600))
    lines = [fill(r, names, line) for line in r.sample(lines, len(lines))]
    cut = max(1, len(lines) // 3)
    asked = r.choice((None, where)) if where else None
    return [step("set_pipeline", stream=stream, program=program(names, text)),
            step("push_lines", stream=stream, time=written(r, when), lines=lines[cut:] or lines),
            step("push_lines", stream=stream, time=written(r, when + later), lines=lines[:cut]),
            search(r, stream, when, when + later + timedelta(seconds=1), r.choice((2, 5, 100)),
                   fill(r, names, asked) if asked else None)]


def items(r, pool, n):
    steps = []
    for stream, (text, lines, where) in zip(r.sample(STREAMS, n), r.deal(pool, n)):
        steps += through(r, stream, text, AGENTS if lines == "UA" else lines, where, names_of(r))
    return steps


def grok(r):
    return items(r, GROK, 2)


def syslog(r):
    steps = []
    for stream, (text, where) in zip(r.sample(STREAMS, 2), r.deal(SYSLOG, 2)):
        steps += through(r, stream, text, r.deal(SYSLOG_LINES, 6), where, names_of(r))
    return steps


def redaction(r):
    steps = []
    for stream, text in zip(r.sample(STREAMS, 2), r.deal(REDACTED, 2)):
        names, redactor = names_of(r), r.deal(REDACTORS, 1)[0]
        rule = f"filters: [{', '.join(r.deal(FILTERS, r.randint(1, 2)))}]"
        rule += f", redactor: {redactor}" if redactor else ""
        steps += through(r, stream, text.replace("<R>", rule), r.deal(SECRETS, 5), None, names)
    return steps


def verdicts(r):
    """Programs one after the other on one stream; a push after every third shows which of them is in force."""
    stream, when, steps = r.choice(STREAMS), instant(r), []
    for n, text in enumerate(r.deal(VERDICTS, 12), 1):
        steps.append(step("set_pipeline", stream=stream, program=text))
        if n % 3 == 0:
            when += timedelta(seconds=r.randint(1, 60))
            steps.append(step("push_lines", stream=stream, time=written(r, when),
                              lines=[fill(r, {}, "<w>=<n>"), '{"a": 1}']))
    return steps


def parsers(r):
    return items(r, PARSERS, 3)


def language(r):
    return items(r, LANGUAGE, 3)


def outcomes(r):
    return items(r, OUTCOMES, 2)


def searches(r):
    """One stream filled out of order, then asked for ranges, fields and limits."""
    stream, t0, gap = r.choice(STREAMS), instant(r), timedelta(milliseconds=r.choice((1, 500, 60000, 3600000)))
    lines = r.sample(EVENTS, len(EVENTS))
    steps = [step("set_pipeline", stream=stream, program=". = parse_json!(.message)")]
    for k, cut in zip((2, 0, 1, 1), (slice(0, 4), slice(4, 7), slice(7, 9), slice(9, 12))):
        steps.append(step("push_lines", stream=stream, time=written(r, t0 + k * gap), lines=lines[cut]))
    asked = [search(r, stream, t0, t0 + 3 * gap, r.choice((3, 12, 1000)), where) for where in r.deal(WHERES, 3)]
    asked += [search(r, stream, t0 + a * gap, t0 + b * gap, limit)
              for a, b, limit in ((0, 2, 100), (1, 2, r.randint(1, 4)), r.choice(((1, 1, 9), (2, 0, 9), (3, 9, 9))),
                                  (0, 3, r.randint(5, 10)))]
    return steps + r.sample(asked, len(asked))


def replaced(r):
    """A program set again, and programs refused before and after there is one in force."""
    stream, names, when = r.choice(STREAMS), names_of(r), instant(r)
    minute, (old, new), (early, *late) = timedelta(minutes=1), r.deal(KEEPING, 2), r.deal(REJECTED, 3)

    def push(k):
        return step("push_lines", stream=stream, time=written(r, when + k * minute),
                    lines=[fill(r, names, "<w> <n>"), "7", ""])

    def put(text):
        return step("set_pipeline", stream=stream, program=program(names, text))

    def look():
        return search(r, stream, when, when + 9 * minute, r.choice((4, 100)))
    return [r.choice((push, lambda k: look()))(0), put(early), r.choice((push, lambda k: look()))(0), put(old), look(),
            push(1), put(new), look(), push(2), *map(put, late), push(3), look()]


def refusals(r):
    """Requests no schema takes, on a stream that has a program and events; none of them changes either."""
    names, when = names_of(r), instant(r)
    stream, other = r.sample(STREAMS, 2)
    good = {"set_pipeline": {"stream": stream, "program": ".late = true"},
            "push_lines": {"stream": stream, "time": written(r, when), "lines": [fill(r, names, "<w> <n>")]},
            "search_lines": {"stream": stream, "start": iso(when), "end": iso(when + timedelta(hours=1)), "limit": 5}}

    def fine(function, **change):
        return step(function, **{**good[function], **change})
    bad = []
    for function, change in (one for group in REFUSED for one in r.deal(group, 2)):
        payload = {**good[function], **change}
        bad.append(step(function, **{k: v for k, v in payload.items() if v is not None}))
    r.shuffle(bad)
    return [fine("set_pipeline", program=program(names, KEEPING[0])), fine("push_lines"), *bad[:3],
            fine("push_lines", lines=[fill(r, names, "<w>"), "7"]), *bad[3:], fine("search_lines"),
            fine(r.choice(("push_lines", "search_lines")), stream=other)]


# theme, whether a hand-written implementation is unlikely to pass it; a round takes each once
THEMES = ((grok, True), (syslog, True), (redaction, True), (verdicts, True), (parsers, True), (language, True),
          (outcomes, False), (searches, False), (replaced, False), (refusals, False))
