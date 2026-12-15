//! What a signal, a system run and an event cost, per operation.
use std::hint::black_box;
use std::time::{Duration, Instant};

use app::prelude::*;
use criterion::{Criterion, criterion_group, criterion_main};

const N: usize = 1024;

type DynSystem = std::rc::Rc<dyn Fn(&mut App, &Ping)>;

struct Ping(u64);
impl Signal for Ping {}
struct Unheard;
impl Signal for Unheard {}
struct Four(u64);
impl Signal for Four {}
struct Click(u64);
impl Event for Click {}

fn sys(_: &mut App, p: &Ping) {
    black_box(p.0);
}
fn sys4(_: &mut App, p: &Four) {
    black_box(p.0);
}

struct Btn;
impl Build for Btn {
    type Widget = Btn;
}
impl Widget for Btn {
    type Builder = Btn;
    fn build(b: Btn, me: Handle<Self>, s: &mut Spawner<'_, Self>) -> Self {
        s.on::<Click>(me, |_: &mut Context<'_, Btn>, e: &Click| {
            black_box(e.0);
        });
        b
    }
}

fn per(b: &mut criterion::Bencher, mut f: impl FnMut()) {
    b.iter_custom(|iters| {
        let mut t = Duration::ZERO;
        for _ in 0..iters {
            let s = Instant::now();
            f();
            t += s.elapsed();
        }
        t / N as u32
    });
}

fn bench(c: &mut Criterion) {
    let mut g = c.benchmark_group("signals");
    let fns: Vec<fn(&mut App, &Ping)> = vec![sys];
    let mut app = App::new();
    app.system(sys)
        .system(sys4)
        .system(sys4)
        .system(sys4)
        .system(sys4);
    let btn = app.spawn(app.root(), Btn);
    app.flush();
    g.bench_function("floor/direct_fn_call", |b| {
        per(b, || {
            for i in 0..N {
                (black_box(&fns)[0])(&mut app, &Ping(i as u64));
            }
        })
    });
    let rcs: Vec<DynSystem> = vec![std::rc::Rc::new(sys)];
    let base = 7u64;
    let caps: Vec<DynSystem> = vec![std::rc::Rc::new(move |_: &mut App, p: &Ping| {
        black_box(p.0 + base);
    })];
    g.bench_function("call/fn_pointer", |b| {
        per(b, || {
            for i in 0..N {
                (black_box(&fns)[0])(&mut app, &Ping(i as u64));
            }
        })
    });
    g.bench_function("call/rc_dyn_fn", |b| {
        per(b, || {
            for i in 0..N {
                (black_box(&rcs)[0])(&mut app, &Ping(i as u64));
            }
        })
    });
    g.bench_function("call/rc_dyn_fn_clone_first", |b| {
        per(b, || {
            for i in 0..N {
                let f = black_box(&rcs)[0].clone();
                f(&mut app, &Ping(i as u64));
            }
        })
    });
    g.bench_function("call/rc_dyn_closure_clone_first", |b| {
        per(b, || {
            for i in 0..N {
                let f = black_box(&caps)[0].clone();
                f(&mut app, &Ping(i as u64));
            }
        })
    });
    g.bench_function("unheard/signal_dropped", |b| {
        per(b, || {
            for _ in 0..N {
                app.signal(black_box(Unheard));
            }
        })
    });
    g.bench_function("one_system/signal_flush_each", |b| {
        per(b, || {
            for i in 0..N {
                app.signal(Ping(i as u64));
                app.flush();
            }
        })
    });
    g.bench_function("one_system/batch_then_flush", |b| {
        per(b, || {
            for i in 0..N {
                app.signal(Ping(i as u64));
            }
            app.flush();
        })
    });
    g.bench_function("four_systems/signal_flush_each", |b| {
        per(b, || {
            for i in 0..N {
                app.signal(Four(i as u64));
                app.flush();
            }
        })
    });
    g.bench_function("event/one_handler_emit_flush_each", |b| {
        per(b, || {
            for i in 0..N {
                app.emit(Click(i as u64), btn);
                app.flush();
            }
        })
    });
    g.bench_function("flush/empty", |b| {
        per(b, || {
            for _ in 0..N {
                black_box(&mut app).flush();
            }
        })
    });
    g.finish();
}
criterion_group!(benches, bench);
criterion_main!(benches);
