//! What a resource lookup costs through the public `App` API, per path:
//! a derived type (static slot) and two generic types (the
//! TypeId map), against a plain struct field.
//!
//! Every access goes through `black_box(&app)` so the lookup can't be
//! hoisted out of the loop; real code has other work between accesses.
//! One iteration is [`PER_ITER`] accesses, and the reported time is per
//! access: `iter_custom` divides the measured time by [`PER_ITER`].

use std::hint::black_box;
use std::marker::PhantomData;
use std::time::{Duration, Instant};

use app::{App, Resource};
use criterion::{Criterion, criterion_group, criterion_main};

/// Accesses per iteration.
const PER_ITER: usize = 1024;

macro_rules! derived {
    ($($name:ident),*) => {$(
        #[derive(Resource)]
        #[repr(C)]
        struct $name {
            v: u64,
            _pad: [u64; 15],
        }
        impl $name {
            fn new() -> Self {
                Self { v: 1, _pad: [0; 15] }
            }
        }
    )*};
}
derived!(
    D0, D1, D2, D3, D4, D5, D6, D7, D8, D9, D10, D11, D12, D13, D14, D15
);

/// Was a hand impl; `Resource` is derive-only now, so `hand_impl` keeps
/// its name and measures a second generic type on the map path, with a
/// default parameter so it is named without one.
#[derive(Resource)]
#[repr(C)]
struct Hand<T = ()> {
    v: u64,
    _pad: [u64; 15],
    _t: PhantomData<T>,
}

/// A generic type: the derive gives it no slot cell.
#[derive(Resource)]
#[repr(C)]
struct Gen<T> {
    v: u64,
    _pad: [u64; 15],
    _t: PhantomData<T>,
}
struct Marker;

/// The baseline: the same value as a plain field.
struct Plain {
    r: D0,
}

fn app() -> App {
    let mut app = App::new();
    app.insert_resource(D0::new());
    app.insert_resource(D1::new());
    app.insert_resource(D2::new());
    app.insert_resource(D3::new());
    app.insert_resource(D4::new());
    app.insert_resource(D5::new());
    app.insert_resource(D6::new());
    app.insert_resource(D7::new());
    app.insert_resource(D8::new());
    app.insert_resource(D9::new());
    app.insert_resource(D10::new());
    app.insert_resource(D11::new());
    app.insert_resource(D12::new());
    app.insert_resource(D13::new());
    app.insert_resource(D14::new());
    app.insert_resource(D15::new());
    app.insert_resource(Hand::<()> {
        v: 1,
        _pad: [0; 15],
        _t: PhantomData,
    });
    app.insert_resource(Gen::<Marker> {
        v: 1,
        _pad: [0; 15],
        _t: PhantomData,
    });
    app
}

/// Time `f` (one iteration of [`PER_ITER`] accesses) and report per access.
fn per_access(b: &mut criterion::Bencher, mut f: impl FnMut() -> u64) {
    b.iter_custom(|iters| {
        let start = Instant::now();
        for _ in 0..iters {
            black_box(f());
        }
        let elapsed = start.elapsed();
        Duration::from_secs_f64(elapsed.as_secs_f64() / PER_ITER as f64)
    });
}

fn scattered(app: &App) -> u64 {
    let mut sum = 0u64;
    for _ in 0..PER_ITER / 16 {
        sum = sum
            .wrapping_add(black_box(app).resource::<D0>().v)
            .wrapping_add(black_box(app).resource::<D1>().v)
            .wrapping_add(black_box(app).resource::<D2>().v)
            .wrapping_add(black_box(app).resource::<D3>().v)
            .wrapping_add(black_box(app).resource::<D4>().v)
            .wrapping_add(black_box(app).resource::<D5>().v)
            .wrapping_add(black_box(app).resource::<D6>().v)
            .wrapping_add(black_box(app).resource::<D7>().v)
            .wrapping_add(black_box(app).resource::<D8>().v)
            .wrapping_add(black_box(app).resource::<D9>().v)
            .wrapping_add(black_box(app).resource::<D10>().v)
            .wrapping_add(black_box(app).resource::<D11>().v)
            .wrapping_add(black_box(app).resource::<D12>().v)
            .wrapping_add(black_box(app).resource::<D13>().v)
            .wrapping_add(black_box(app).resource::<D14>().v)
            .wrapping_add(black_box(app).resource::<D15>().v);
    }
    sum
}

fn resources(c: &mut Criterion) {
    let mut app = app();
    let mut plain = Plain { r: D0::new() };
    let mut g = c.benchmark_group("resources");

    g.bench_function("read_same/plain_field", |b| {
        per_access(b, || {
            let mut s = 0u64;
            for _ in 0..PER_ITER {
                s = s.wrapping_add(black_box(&plain).r.v);
            }
            s
        })
    });
    g.bench_function("read_same/derived", |b| {
        per_access(b, || {
            let mut s = 0u64;
            for _ in 0..PER_ITER {
                s = s.wrapping_add(black_box(&app).resource::<D0>().v);
            }
            s
        })
    });
    g.bench_function("read_same/hand_impl", |b| {
        per_access(b, || {
            let mut s = 0u64;
            for _ in 0..PER_ITER {
                s = s.wrapping_add(black_box(&app).resource::<Hand>().v);
            }
            s
        })
    });
    g.bench_function("read_same/generic", |b| {
        per_access(b, || {
            let mut s = 0u64;
            for _ in 0..PER_ITER {
                s = s.wrapping_add(black_box(&app).resource::<Gen<Marker>>().v);
            }
            s
        })
    });
    g.bench_function("read_scattered/derived", |b| {
        per_access(b, || scattered(&app))
    });
    g.bench_function("write_same/plain_field", |b| {
        per_access(b, || {
            for i in 0..PER_ITER {
                black_box(&mut plain).r.v = i as u64;
            }
            0
        })
    });
    g.bench_function("write_same/derived", |b| {
        per_access(b, || {
            for i in 0..PER_ITER {
                black_box(&mut app).resource_mut::<D0>().v = i as u64;
            }
            0
        })
    });
    g.finish();
}

criterion_group!(benches, resources);
criterion_main!(benches);
