//! Special handling for AVM2 orphan objects

use crate::context::UpdateContext;
use crate::display_object::{DisplayObject, DisplayObjectWeak, TDisplayObject};
use gc_arena::{Collect, Mutation};
use std::collections::HashSet;
use std::rc::Rc;

/// The list of 'orphan' objects - these objects have no parent,
/// so we need to manually run their frames in `run_all_phases_avm2` to match
/// Flash's behavior. Clips are added to this list with `add_orphan_movie`.
/// and are removed automatically by `cleanup_dead_orphans`.
///
/// We store `DisplayObjectWeak`, since we don't want to keep these objects
/// alive if they would otherwise be garbage-collected. The movie will
/// stop ticking whenever garbage collection runs if there are no more
/// strong references around (this matches Flash's behavior).
#[derive(Collect)]
#[collect(no_drop)]
pub struct OrphanManager<'gc> {
    orphans: Rc<Vec<DisplayObjectWeak<'gc>>>,
    #[collect(require_static)]
    orphan_ptrs: HashSet<usize>,
    #[collect(require_static)]
    has_timeline_orphan: bool,
    #[collect(require_static)]
    stage_needs_full_walk: bool,
    pending_goto_clips: Vec<DisplayObject<'gc>>,
}

impl<'gc> OrphanManager<'gc> {
    #[inline]
    pub fn len(&self) -> usize {
        self.orphans.len()
    }

    #[inline]
    pub fn mark_stage_dirty(&mut self) {
        self.stage_needs_full_walk = true;
        self.pending_goto_clips.clear();
    }

    #[inline]
    pub fn clear_stage_dirty(&mut self) {
        self.stage_needs_full_walk = false;
        self.pending_goto_clips.clear();
    }

    #[inline]
    pub fn take_stage_dirty(&mut self) -> bool {
        let was = self.stage_needs_full_walk;
        self.stage_needs_full_walk = false;
        if was {
            self.pending_goto_clips.clear();
        }
        was
    }

    #[inline]
    pub fn mark_clip_dirty(&mut self, dobj: DisplayObject<'gc>) {
        if !self.stage_needs_full_walk {
            self.pending_goto_clips.push(dobj);
        }
    }

    #[inline]
    pub fn take_pending_goto_clips(&mut self) -> Vec<DisplayObject<'gc>> {
        std::mem::take(&mut self.pending_goto_clips)
    }

    #[inline]
    pub fn has_timeline_orphan(&self) -> bool {
        self.has_timeline_orphan
    }

    fn orphans_mut(&mut self) -> &mut Vec<DisplayObjectWeak<'gc>> {
        Rc::make_mut(&mut self.orphans)
    }

    /// Adds a `MovieClip` to the orphan list. In AVM2, movies advance their
    /// frames even when they are not on a display list. Unfortunately,
    /// multiple SWFS rely on this behavior, so we need to match Flash's
    /// behavior. This should not be called manually - `movie_clip` will
    /// call it when necessary.
    pub fn add_orphan_obj(&mut self, dobj: DisplayObject<'gc>) {
        if !dobj.placed_by_avm2_script() {
            self.has_timeline_orphan = true;
        }
        let ptr = dobj.as_ptr() as usize;
        if self.orphan_ptrs.insert(ptr) {
            self.orphans_mut().push(dobj.downgrade());
        }
    }

    pub fn each_orphan_obj(
        context: &mut UpdateContext<'gc>,
        mut f: impl FnMut(DisplayObject<'gc>, &mut UpdateContext<'gc>),
    ) {
        // Clone the Rc before iterating over it. Any modifications must go through
        // `Rc::make_mut` in `orphan_objects_mut`, which will leave this `Rc` unmodified.
        // This ensures that any orphan additions/removals done by `f` will not affect
        // the iteration in this method.
        let orphan_objs: Rc<_> = context.orphan_manager.orphans.clone();

        for orphan in orphan_objs.iter() {
            if let Some(dobj) = valid_orphan(*orphan, context.gc()) {
                f(dobj, context);
            }
        }
    }

    /// Called at the end of `run_all_phases_avm2` - removes any movies
    /// that have been garbage collected, or are no longer orphans
    /// (they've since acquired a parent).
    pub fn cleanup_dead_orphans(&mut self, mc: &Mutation<'gc>) {
        self.has_timeline_orphan = false;
        let ptrs = &mut self.orphan_ptrs;
        Rc::make_mut(&mut self.orphans).retain(|d| {
            let keep = if let Some(dobj) = valid_orphan(*d, mc) {
                dobj.placed_by_avm2_script()
            } else {
                false
            };
            if !keep {
                ptrs.remove(&(d.as_ptr() as usize));
            }
            keep
        });
    }
}

impl Default for OrphanManager<'_> {
    fn default() -> Self {
        Self {
            orphans: Rc::new(Vec::new()),
            orphan_ptrs: HashSet::new(),
            has_timeline_orphan: false,
            stage_needs_full_walk: true,
            pending_goto_clips: Vec::new(),
        }
    }
}

/// If the provided `DisplayObjectWeak` should have frames run, returns
/// Some(clip) with an upgraded `MovieClip`.
/// If this returns `None`, the entry should be removed from the orphan list.
fn valid_orphan<'gc>(
    dobj: DisplayObjectWeak<'gc>,
    mc: &Mutation<'gc>,
) -> Option<DisplayObject<'gc>> {
    dobj.upgrade(mc).filter(|dobj| dobj.parent().is_none())
}
