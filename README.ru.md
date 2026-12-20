# RslPython

[![CI](https://github.com/Raasaal511/RslPython/actions/workflows/ci.yml/badge.svg)](https://github.com/Raasaal511/RslPython/actions/workflows/ci.yml)
[![Version](https://img.shields.io/badge/version-0.3.0-blue)](CHANGELOG.md)
[![License: MIT](https://img.shields.io/badge/license-MIT-green)](LICENSE)

[English](README.md) | **Русский**

**RslPython** — язык с синтаксисом Python, в котором аннотации типов действительно работают, а HTTP-сервер, `async` и параллельные вычисления встроены. Интерпретатор написан на Rust и не зависит от CPython.

```python
import web

app = web.App()

@app.get("/hello/{name}")
async def hello(req):
    return {"message": f"Hello, {req['params']['name']}!"}

app.run(8080)
```

Это вся программа: без установки пакетов, виртуального окружения и отдельного сервера.

> **Версия 0.3.0.** RslPython предназначен для HTTP API, внутренних сервисов и инструментов командной строки. Каждое изменение проверяется на Linux, macOS и Windows, а поведение сравнивается с CPython. До версии 1.0 выпуски могут содержать несовместимые изменения, все они отмечены в [списке изменений](CHANGELOG.md). Перед использованием в продакшене прочитай [ограничения](#ограничения).

## Содержание

- [Какие проблемы решает](#какие-проблемы-решает)
- [Для чего подходит](#для-чего-подходит)
- [Установка](#установка)
- [Первые шаги](#первые-шаги)
- [Примеры](#примеры)
- [Динамическая и строгая типизация](#динамическая-и-строгая-типизация)
- [Скорость](#скорость)
- [Как это устроено](#как-это-устроено)
- [Ограничения](#ограничения)
- [Планы](#планы)
- [Разработка](#разработка)

## Какие проблемы решает

| Проблема в Python | Как в RslPython |
| --- | --- |
| Аннотации — только подсказки: `n: int = "text"` спокойно выполнится | Аннотация обязательна к исполнению. Ошибка видна до запуска или в момент, когда неверное значение попадает в типизированное имя |
| Для проверки типов нужен отдельный инструмент, и данных из JSON он не видит | Проверка встроена: `rslpython --check` до запуска и проверка входящих данных во время работы |
| Для API нужны фреймворк, ASGI-сервер и окружение | `import web`: сервер, роутинг и JSON уже внутри одного исполняемого файла |
| В обычной сборке CPython потоки не ускоряют вычисления из-за GIL | `task.map` считает на всех ядрах. У каждого воркера своя память, поэтому GIL не нужен |
| Числовые циклы на чистом Python медленные | Целочисленные функции работают в 2–4 раза быстрее CPython без изменений в коде |

## Для чего подходит

- HTTP API и небольшие сервисы, которые отдают JSON и ходят в другие сервисы
- скрипты, где важна проверка входных данных
- вычисления на нескольких ядрах
- изучение того, как устроены языки: лексер, парсер, проверка типов, байткод и виртуальная машина лежат в отдельных небольших пакетах

Пока **не** подходит, если нужны библиотеки из PyPI (Django, NumPy, SQLAlchemy), база данных кроме Postgres или проверенная годами стабильность. Здесь лучше взять CPython.

## Установка

### Windows

Открой PowerShell и выполни:

```powershell
irm https://raw.githubusercontent.com/Raasaal511/RslPython/main/scripts/install.ps1 | iex
```

Скрипт скачивает `rslpython.exe` в `%LOCALAPPDATA%\Programs\rslpython` и добавляет эту папку в `PATH` твоего пользователя. Права администратора не нужны. Открой новый терминал, и команда `rslpython` заработает.

### macOS и Linux

```bash
curl -fsSL https://raw.githubusercontent.com/Raasaal511/RslPython/main/scripts/install.sh | bash
```

Скрипт скачивает готовый файл в `~/.local/bin/rslpython`. Если файла для твоей системы нет, он собирает проект через Cargo. Если команда не находится, добавь папку в `PATH`:

```bash
export PATH="$HOME/.local/bin:$PATH"
```

### Готовый файл

Файл можно скачать и вручную со страницы [Releases](https://github.com/Raasaal511/RslPython/releases):

| Система | Файл |
| --- | --- |
| macOS, Apple Silicon | `rslpython-aarch64-apple-darwin` |
| macOS, Intel | `rslpython-x86_64-apple-darwin` |
| Linux, x86-64 | `rslpython-x86_64-unknown-linux-gnu` |
| Linux, ARM64 | `rslpython-aarch64-unknown-linux-gnu` |
| Windows, x86-64 | `rslpython-x86_64-pc-windows-msvc.exe` |

Контрольные суммы лежат рядом в `SHA256SUMS`. В Windows переименуй файл в `rslpython.exe` и положи в папку из `PATH`. В macOS и Linux:

```bash
mkdir -p ~/.local/bin
chmod +x rslpython-*
mv rslpython-* ~/.local/bin/rslpython
```

Файлы не подписаны, поэтому система может предупредить о файле, скачанном через браузер. В macOS выполни `xattr -d com.apple.quarantine ~/.local/bin/rslpython`, в Windows — `Unblock-File rslpython.exe`.

### Из исходников

Нужны [Rust](https://rustup.rs) и компилятор C (в Windows это Visual Studio Build Tools с компонентом C++).

```bash
git clone https://github.com/Raasaal511/RslPython.git
cd RslPython
cargo install --path crates/rslpython --locked
```

### VS Code

Расширение в папке [`editors/vscode`](editors/vscode) подсвечивает файлы `.rspy`, показывает ошибки типов в редакторе, запускает программы и тесты. Как его собрать и установить, описано в его README.

### Проверка и удаление

```bash
rslpython --version      # rslpython 0.3.0
rm ~/.local/bin/rslpython # удалить в macOS и Linux
```

Удалить в Windows:

```powershell
Remove-Item -Recurse "$env:LOCALAPPDATA\Programs\rslpython"
```

## Первые шаги

Создай `hello.rspy`:

```python
name = "мир"
print(f"Привет, {name}!")
```

```bash
rslpython hello.rspy
```

| Команда | Что делает |
| --- | --- |
| `rslpython` | интерактивный режим |
| `rslpython file.rspy` | запускает программу |
| `rslpython -c "print(2 ** 100)"` | запускает строку |
| `rslpython --check file.rspy` | проверяет типы без запуска, вместо файла можно указать папку |
| `rslpython test` | запускает тесты проекта |
| `rslpython --disasm file.rspy` | показывает байткод |

## Примеры

### Классы и типы

```python
class Order:
    def __init__(self, name: str, price: float, count: int = 1):
        self.name = name
        self.price = price
        self.count = count

    def total(self) -> float:
        return self.price * self.count

orders = [Order("tea", 2.5, 4), Order("cup", 12.0)]
for order in orders:
    print(f"{order.name:<5} {order.total():>8.2f}")
print("sum:", sum(order.total() for order in orders))
```

```text
tea      10.00
cup      12.00
sum: 22.0
```

### Веб-сервис

```python
import time
import web

app = web.App()
users = {7: "Ada"}

@app.get("/users/{id}")
async def get_user(req):
    user_id = int(req["params"]["id"])
    if user_id not in users:
        raise web.HttpException(404, f"no user {user_id}")
    return {"id": user_id, "name": users[user_id]}

@app.post("/users")
async def create_user(req):
    body = req["json"]
    return {"status": 201, "body": {"name": body["name"].title()}}

@app.get("/slow")
async def slow(req):
    await time.sleep(1)  # остальные запросы продолжают работать
    return "done"

app.run(8080)
```

```bash
curl http://127.0.0.1:8080/users/7
# {"id":7,"name":"Ada"}
curl -X POST -H "Content-Type: application/json" -d '{"name": "rasul"}' http://127.0.0.1:8080/users
# {"name":"Rasul"}
```

### Проект и тесты

Папка становится пакетом: `import app.users`, `from app.users import User`, внутри пакета `from .db import connect`. Тесты лежат в файлах `test_*.rspy`:

```python
from app.prices import total
from testing import raises

def test_total():
    prices = [1, 2]
    assert total(prices) == 4

def test_wrong_type():
    with raises(TypeError):
        total(5)
```

`rslpython test` находит их сам, а под упавшим `assert` показывает значения: `total(prices) is 3`. Код выхода 1 останавливает сборку в CI.

### Вычисления на всех ядрах

```python
import task

def count_primes(limit: int) -> int:
    found = 0
    for n in range(2, limit):
        prime = True
        i = 2
        while i * i <= n:
            if n % i == 0:
                prime = False
                break
            i += 1
        if prime:
            found += 1
    return found

# Задачи распределяются между ядрами, порядок результатов сохраняется.
print(task.map(count_primes, [50000, 60000, 70000, 80000]))
```

```text
[5133, 6057, 6935, 7837]
```

### Postgres

```python
import os
import postgres
from dataclasses import dataclass

@dataclass
class User:
    id: int
    email: str

db = postgres.Pool(os.getenv("DATABASE_URL"), size=10)

@app.get("/users/{id}")
async def get_user(req):
    sql = "select id, email from users where id = $1"
    return await db.one(sql, [int(req["params"]["id"])], User)

@app.post("/pay")
async def pay(req):
    async with db.transaction() as tx:  # исключение отменит всё
        await tx.execute("update accounts set sum = sum - $1 where id = $2", [5, 1])
        await tx.execute("update accounts set sum = sum + $1 where id = $2", [5, 2])
    return "paid"
```

Драйвер встроен. Все воркеры берут соединения из одного пула, а `await` не задерживает другие запросы. Строки читаются сразу в класс с проверкой типов. Готовый сервис лежит в [`examples/postgres.rspy`](examples/postgres.rspy).

### HTTP-клиент

```python
import http

client = http.Client("https://api.example.com")
client.timeout(10)

res = client.get("/users", {"page": 1})
res.raise_for_status()
print(res.json())

pages = client.all(["/users/1", "/users/2", "/users/3"])  # запросы идут параллельно
```

Другие примеры лежат в [`examples/`](examples), всё остальное описано в [справочнике языка](docs/language.md) (на английском).

## Динамическая и строгая типизация

В RslPython два режима с одним синтаксисом. Режим выбирает не файл и не настройка, а **каждое отдельное имя**: есть аннотация — строгое, нет — динамическое.

### Динамический режим

Без аннотаций всё как в обычном Python. Имя может менять тип:

```python
x = 1
x = "теперь строка"
x = [1, 2, 3]
```

Удобно для быстрых скриптов и данных, форма которых заранее неизвестна.

### Строгий режим

Аннотация — это договор, который действует всё время жизни имени:

```python
n: int = 1
n = n + 1      # можно
n = "text"     # ошибка ещё до запуска
```

Договор действует для переменных, параметров и результата функции:

```python
def price_with_tax(price: float, rate: float) -> float:
    return price * (1 + rate)

print("start")
price_with_tax("100", 0.2)
```

```text
[E0203] Error: argument 1 of `price_with_tax` expects `float`, found `str`
   ╭─[ static.rspy:5:16 ]
   │
 5 │ price_with_tax("100", 0.2)
   │                ──┬──
   │                  ╰──── argument 1 of `price_with_tax` expects `float`, found `str`
───╯
```

Слово `start` не напечаталось: ошибка найдена до запуска программы.

### Где режимы встречаются

Самые неприятные ошибки приходят с данными: из JSON, из запроса, из файла. Их тип до запуска неизвестен, поэтому значение проверяется один раз — на входе в строгую часть:

```python
import json

def age_next_year(age: int) -> int:
    return age + 1

user = json.loads('{"name": "Ada", "age": "36"}')
print(age_next_year(user["age"]))
```

Возраст пришёл строкой. Обычный Python упал бы внутри функции на `age + 1`, а в более длинной программе — гораздо дальше от причины. RslPython останавливается на границе:

```text
[E0306] Error: expected `int`, found `str`
   ╭─[ user.rspy:7:7 ]
   │
 7 │ print(age_next_year(user["age"]))
   │       ─────────────┬────────────
   │                    ╰────────────── expected `int`, found `str`
───╯
```

Это обычный `TypeError`, его можно поймать через `except`.

### JSON сразу в класс

```python
import json
from dataclasses import dataclass

@dataclass
class Item:
    title: str
    price: int

@dataclass
class Order:
    id: int
    items: list[Item]
    note: str | None = None

order = json.loads('{"id": 7, "items": [{"title": "tea", "price": 3}]}', Order)
print(order.items[0].title)

try:
    json.loads('{"id": 8, "items": [{"title": "tea", "price": "3"}]}', Order)
except ValueError as error:
    print(error)
```

```text
tea
items[0].price: expected `int`, found `str`
```

Класс можно передать и в `res.json(Order)` HTTP-клиента, а вместо класса указать тип вроде `list[Order]`. Обработчик `web` может вернуть объект `@dataclass`, он уйдёт как JSON.

### Когда что проверяется

| Ситуация | Когда видна ошибка |
| --- | --- |
| `n: int = "text"` | до запуска |
| вызов `f("text")`, если `f(n: int)` | до запуска |
| неизвестное поле или метод, забытый или лишний аргумент, в том числе у классов из других файлов проекта | до запуска |
| динамическое значение попадает в типизированное имя или параметр | во время работы, на входе |
| функция с `-> int` вернула не то | до запуска, если тип известен, иначе при возврате |
| функция с `-> int` закончилась без `return` | при возврате |
| переменной присвоено значение уже доказанного типа | проверка не нужна и не выполняется |
| код без аннотаций | как в Python |

Доступные типы: `int`, `float`, `str`, `bool`, `None`, `list`, `tuple`, `dict`, `set` и классы, а также типы элементов (`list[int]`, `dict[str, int]`) и варианты (`str | None`). Наследник подходит там, где ожидается базовый класс. Значение, которое может быть `None`, нужно проверить перед использованием.

`const` запрещает переприсваивание:

```python
const LIMIT = 100
LIMIT = 200    # ошибка до запуска
```

### С чего начать

Пиши без аннотаций, пока ищешь решение. Когда форма данных понятна, добавь типы на границах: параметры функций, результат, поля из JSON. Переписывать остальное не нужно.

## Скорость

Один и тот же файл запускается в CPython 3.12 и RslPython, результаты обязаны совпасть. Время полное, вместе с запуском интерпретатора: около 2 мс у RslPython и 12 мс у CPython.

| Тест | CPython | RslPython | Быстрее |
| --- | ---: | ---: | ---: |
| цикл со сложением | 118,2 мс | 11,1 мс | **10,7×** |
| дробные числа | 62,4 мс | 7,9 мс | **7,9×** |
| вызовы функций | 40,1 мс | 8,5 мс | **4,7×** |
| словари | 35,7 мс | 9,2 мс | **3,9×** |
| поиск простых чисел | 48,4 мс | 12,4 мс | **3,9×** |
| списки | 37,3 мс | 11,3 мс | **3,3×** |
| рекурсия, `fib(28)` | 34,0 мс | 11,0 мс | **3,1×** |
| методы классов | 37,4 мс | 12,7 мс | **2,9×** |
| строки | 39,5 мс | 14,8 мс | **2,7×** |

Измерено на Apple M4 под macOS. Отношение зависит от процессора и версии CPython, на старых серверных процессорах оно обычно ниже. Проверь на своём компьютере, команды лежат в [`benches/`](benches/README.md).

Ответ с небольшим JSON, 32 соединения, по 2 воркера:

| Сервер | Запросов в секунду | 99% ответов быстрее |
| --- | ---: | ---: |
| RslPython `web` | **45 000** | 2,2 мс |
| FastAPI + uvicorn (uvloop) | 14 000 | 6,3 мс |

В реальном сервисе время чаще уходит на базу и сеть, поэтому разница будет меньше.

Измерено на 2 ядрах Intel Xeon 2,1 ГГц под Linux. Генератор нагрузки работал на той же машине, разброс между запусками заметный. Проверь на своём компьютере, команды лежат в [`benches/`](benches/README.md).

## Как это устроено

```text
исходник → лексер → парсер → проверка типов → регистровый байткод → виртуальная машина
```

- Проверка типов отмечает, какие значения доказаны. Переменные с доказанным типом во время работы не перепроверяются.
- Если функция работает только с целыми числами и ничего не меняет снаружи, она выполняется на обычных 64-битных регистрах. Если число перестаёт помещаться, вызов повторяется в общем режиме, поэтому результат всегда точный.
- Интерпретаторы не делят память. Воркеры получают копии данных, GIL нет.
- Сервер построен на `tokio` и `hyper`. `await` приостанавливает один запрос, а воркер занимается другими.
- Поведение сверяется с CPython: ожидаемые результаты в [`tests/compat`](tests/compat) записаны самим Python.

Подробности на английском: [архитектура](docs/architecture.md), [принятые решения](docs/adr), [коды ошибок](docs/errors.md).

## Ограничения

- Пакеты из PyPI и C-расширения не работают, стандартная библиотека небольшая: `math`, `json`, `re`, `dataclasses`, `datetime`, `zoneinfo`, `time`, `random`, `secrets`, `hashlib`, `hmac`, `uuid`, `base64`, `sys`, `os`, `fs`, `dotenv`, `http`, `web`, `postgres`, `logging`, `task`, `testing`.
- Нет `yield`, `match` и `:=`.
- Из баз данных поддерживается только Postgres. Типа `decimal` пока нет, поэтому `numeric` приходит строкой.
- Сервер говорит по HTTP/1.1 без TLS, для HTTPS поставь перед ним nginx или Caddy.
- У каждого воркера сервера своя копия глобальных переменных. Общее состояние храни вне процесса, например в Postgres.
- Объекты, которые ссылаются друг на друга по кругу, не освобождаются из памяти.

## Планы

Порядок и причины описаны в [docs/roadmap.md](docs/roadmap.md).

- [x] Postgres
- [x] `list[int]`, `str | None`
- [x] проверяемые поля классов и классы данных
- [x] JSON сразу в класс
- [x] пакеты-папки и `rslpython test`
- [x] `bytes`, даты и часовые пояса
- [x] логирование и остановка сервера без потери запросов
- [x] файлы, `sys.argv`, `.env`, `re`, `random`, `hashlib`, `uuid`
- [ ] генераторы (`yield`)
- [ ] TLS
- [ ] компиляция типизированных функций в машинный код
- [ ] модуль `gpu`

Пока версия начинается с нуля (`0.x`), обновление может менять язык. Такие изменения отмечены восклицательным знаком в [списке изменений](CHANGELOG.md).

## Разработка

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo build --release -p rslpython
python3 scripts/compat.py    # совпадает ли поведение с CPython
python3 benches/run.py       # скорость
```

Нашёл ошибку — [открой issue](https://github.com/Raasaal511/RslPython/issues) с программой, которая её показывает. Правила для изменений: [CONTRIBUTING.md](CONTRIBUTING.md).

## Лицензия

[MIT](LICENSE)
