//! Other cores that help with the painting of a large window.

use std::sync::{Condvar, Mutex, Once};

type Work<'a> = &'a (dyn Fn() + Sync);

struct Crew {
    work: Option<Work<'static>>,
    /// Tells one work from the next.
    turn: u64,
    /// So many are at it.
    busy: usize,
}

static CREW: Mutex<Crew> = Mutex::new(Crew {
    work: None,
    turn: 0,
    busy: 0,
});
static NEWS: Condvar = Condvar::new();

/// Does `work` here, and on other cores at the same time if they come before
/// it is done. One that is held up elsewhere is not waited for.
pub fn share(work: Work) {
    static START: Once = Once::new();
    START.call_once(|| {
        for _ in 0..3 {
            let name = std::thread::Builder::new().name("paint".into());
            let _ = name.stack_size(256 << 10).spawn(help);
        }
    });
    /// Nobody uses the work any more after this, not even if it panicked.
    struct End;
    impl Drop for End {
        fn drop(&mut self) {
            let mut crew = CREW.lock().unwrap();
            crew.work = None;
            drop(NEWS.wait_while(crew, |c| c.busy > 0));
        }
    }
    // Safe because of that.
    let forever = unsafe { std::mem::transmute::<Work, Work<'static>>(work) };
    let mut crew = CREW.lock().unwrap();
    crew.work = Some(forever);
    crew.turn += 1;
    drop(crew);
    NEWS.notify_all();
    let _end = End;
    work();
}

fn help() {
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            CREW.lock().unwrap().busy -= 1;
            NEWS.notify_all();
        }
    }
    let mut last = 0;
    loop {
        let idle = |c: &mut Crew| c.work.is_none() || c.turn == last;
        let mut crew = NEWS.wait_while(CREW.lock().unwrap(), idle).unwrap();
        let Some(work) = crew.work else { continue };
        last = crew.turn;
        crew.busy += 1;
        drop(crew);
        let _done = Done;
        work();
    }
}
