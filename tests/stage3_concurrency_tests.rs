use std::time::Instant;

use nova::run_source_with_output;

fn run_interp(src: &str) -> String {
    let mut out = Vec::new();
    run_source_with_output("stage3.nv", src, &mut out)
        .unwrap_or_else(|e| panic!("unexpected interpreter error:\n{}\n---\n{}", e, src));
    String::from_utf8(out).unwrap().replace("\r\n", "\n")
}

#[test]
fn non_blocking_async_fn_and_await_all() {
    let src = "\
import time

enum Status:
    Ok(code: ig)

class Boxed:
    val: ig = 0
    init(self, v: ig):
        self.val = v

async fn work(id: ig, delay_ms: ig):
    time.sleep_ms(delay_ms)
    b = Boxed(id * 10)
    st = Status.Ok(b.val + 1)
    return st.code + b.val

t1 = work(1, 60)
t2 = work(2, 60)
t3 = work(3, 60)
t4 = work(4, 60)
results = await_all([t1, t2, t3, t4])
print(results)
";
    let start = Instant::now();
    let out = run_interp(src);
    let elapsed_ms = start.elapsed().as_millis();
    assert_eq!(out.trim(), "[21, 41, 61, 81]");
    // 4 x 60ms tasks running concurrently on WorkerPool should finish well under 220ms
    assert!(
        elapsed_ms < 220,
        "expected parallel async_fn execution under 220ms, took {}ms",
        elapsed_ms
    );
}

#[test]
fn pooled_spawn_with_nested_await_and_many_tasks() {
    let src = "\
import time

async fn leaf(n: ig):
    time.sleep_ms(5)
    return n * 2

async fn mid(x: ig):
    a = spawn (x + 1)
    b = leaf(x)
    return await a + await b

tasks = []
for i in range(1 to 17):
    tasks.add(mid(i))

vals = await_all(tasks)
print(sum(vals))
";
    let out = run_interp(src);
    // Sum for i=1..16 of ((i + 1) + 2*i) = sum(3i + 1) = 3*(16*17/2) + 16 = 408 + 16 = 424
    assert_eq!(out.trim(), "424");
}

#[test]
fn bounded_and_closable_channel_operations() {
    let src = "\
import time

ch = Channel(2)
print(ch.is_empty())
print(ch.try_send(10))
print(ch.try_send(20))
print(ch.try_send(30))
print(ch.len())
print(ch.is_empty())

# Wait briefly with recv_timeout on non-empty then empty
print(ch.recv_timeout(20))
print(ch.try_receive())
print(ch.try_receive())
print(ch.recv_timeout(15))

# Blocking producer + bounded capacity backpressure
async fn producer(c):
    c.send(\"a\")
    c.send(\"b\")
    c.send(\"c\")
    c.close()

t = producer(ch)
time.sleep_ms(20)
print(receive(ch))
print(ch.receive())
print(ch.receive())
await t
print(ch.is_closed())

send_err = false
try:
    ch.send(\"after_close\")
handle ValueError:
    send_err = true
print(send_err)

recv_err = false
try:
    ch.receive()
handle EmptyCollectionError:
    recv_err = true
print(recv_err)
";
    let out = run_interp(src);
    assert_eq!(
        out.trim(),
        "true\ntrue\ntrue\nfalse\n2\nfalse\n10\n20\nnull\nnull\na\nb\nc\ntrue\ntrue\ntrue"
    );
}

#[test]
fn task_timeouts_await_any_and_task_cancel() {
    let src = "\
import time

async fn slow():
    time.sleep_ms(120)
    return 99

async fn fast():
    time.sleep_ms(15)
    return 7

t_slow = slow()
print(t_slow.is_done())

timed_out = false
try:
    t_slow.wait_timeout(15)
handle TimeoutError as err:
    timed_out = true
print(timed_out)

timed_out2 = false
try:
    await_timeout(t_slow, 10)
handle TimeoutError:
    timed_out2 = true
print(timed_out2)

winner = await_any([slow(), fast()])
print(winner)

# Ensure t_slow finishes cleanly
print(await t_slow)
print(t_slow.is_done())
";
    let out = run_interp(src);
    assert_eq!(out.trim(), "false\ntrue\ntrue\n7\n99\ntrue");
}

#[test]
fn cancellation_token_and_cooperative_shutdown() {
    let src = "\
import time

tok = CancellationToken()
print(tok.is_cancelled())

async fn worker(token, ch):
    ok = token.sleep_ms(150)
    if token.is_cancelled():
        ch.send(token.reason())
        token.throw_if_cancelled()
    ch.send(\"finished\")
    return ok

ch = Channel()
t = worker(tok, ch)
time.sleep_ms(15)
tok.cancel(\"user aborted\")
print(tok.is_cancelled())
print(tok.reason())
print(ch.receive())

caught = false
try:
    await t
handle CancelledError as ce:
    caught = \"user aborted\" in str(ce)
print(caught)
";
    let out = run_interp(src);
    assert_eq!(out.trim(), "false\ntrue\nuser aborted\nuser aborted\ntrue");
}

#[test]
fn worker_error_propagation_and_manual_task_cancel() {
    let src = "\
import time

async fn fail_later():
    time.sleep_ms(10)
    throw ValueError(\"boom in worker\")

t = fail_later()
got_err = false
try:
    t.wait()
handle ValueError as e:
    got_err = \"boom in worker\" in str(e)
print(got_err)

# Saturate with a slower task that checks cancellation or cancel immediately
tok = CancellationToken()
tok.cancel(\"stopped\")
async fn guarded(token):
    token.throw_if_cancelled()
    return 1

cancelled_err = false
try:
    await guarded(tok)
handle CancelledError:
    cancelled_err = true
print(cancelled_err)

async fn sleepy():
    time.sleep_ms(120)
    return 42

ts = sleepy()
did_cancel = ts.cancel(\"manual stop\")
print(did_cancel)
print(ts.is_cancelled())
manual_caught = false
try:
    await ts
handle CancelledError as e:
    manual_caught = \"manual stop\" in str(e)
print(manual_caught)
";
    let out = run_interp(src);
    assert_eq!(out.trim(), "true\ntrue\ntrue\ntrue\ntrue");
}
