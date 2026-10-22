//! Optional presentation transforms for the bounded overview-entry fade.
//! Foreign windows are read-only; callers supply only registered own surfaces.
use crate::companion_motion::Surface;
use crate::model::Frame;
use crate::native::SLSMainConnectionID;
use core_foundation::base::CFTypeRef;
use libc::c_void;
use std::sync::OnceLock;
use std::time::Duration;

pub(crate) const FADE_DURATION: Duration = Duration::from_millis(180);
pub(crate) const FADE_INTERVAL: Duration = Duration::from_nanos(8_333_333);

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Transform {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    tx: f64,
    ty: f64,
}

impl Transform {
    pub(crate) const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        tx: 0.0,
        ty: 0.0,
    };

    fn valid(self) -> bool {
        [self.a, self.b, self.c, self.d, self.tx, self.ty]
            .iter()
            .all(|v| v.is_finite())
            && (self.a * self.d - self.b * self.c).abs() > 1e-8
    }

    fn at_offset(self, dx: f64, dy: f64) -> Self {
        // SkyLight's inverse map already includes global placement (a normal
        // window uses tx=-x, ty=-y), independent of its model bounds. Express
        // each companion's local origin in owner-local coordinates before the
        // inverse map. Copying the matrix unchanged collapses their offsets.
        Self {
            tx: self.tx - dx,
            ty: self.ty - dy,
            ..self
        }
    }

    pub(crate) fn normal(frame: Frame) -> Self {
        Self {
            tx: -frame.x,
            ty: -frame.y,
            ..Self::IDENTITY
        }
    }
}

type GetTransform = unsafe extern "C" fn(i32, u32, *mut Transform) -> i32;
type SetTransform = unsafe extern "C" fn(CFTypeRef, u32, i32, i32, Transform);
type SetAlpha = unsafe extern "C" fn(CFTypeRef, u32, f32);
type GetAlpha = unsafe extern "C" fn(i32, u32, *mut f32) -> i32;
struct Api {
    get: GetTransform,
    set: SetTransform,
    alpha: SetAlpha,
    get_alpha: GetAlpha,
}

unsafe fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| {
        let get = libc::dlsym(libc::RTLD_DEFAULT, c"SLSGetWindowTransform".as_ptr());
        let set = libc::dlsym(
            libc::RTLD_DEFAULT,
            c"SLSTransactionSetWindowTransform".as_ptr(),
        );
        let alpha = libc::dlsym(libc::RTLD_DEFAULT, c"SLSTransactionSetWindowAlpha".as_ptr());
        let get_alpha = libc::dlsym(libc::RTLD_DEFAULT, c"SLSGetWindowAlpha".as_ptr());
        if [get, set, alpha, get_alpha].iter().any(|p| p.is_null()) {
            return None;
        }
        Some(Api {
            get: std::mem::transmute::<*mut c_void, GetTransform>(get),
            set: std::mem::transmute::<*mut c_void, SetTransform>(set),
            alpha: std::mem::transmute::<*mut c_void, SetAlpha>(alpha),
            get_alpha: std::mem::transmute::<*mut c_void, GetAlpha>(get_alpha),
        })
    })
    .as_ref()
}

pub(crate) unsafe fn available() -> bool {
    api().is_some()
}

pub(crate) unsafe fn owner_transform(owner: u32) -> Option<Transform> {
    let mut t = Transform::IDENTITY;
    ((api()?.get)(SLSMainConnectionID(), owner, &mut t) == 0 && t.valid()).then_some(t)
}

pub(crate) unsafe fn apply(tx: CFTypeRef, surface: Surface, owner: Transform, alpha: f32) {
    if let Some(api) = api() {
        (api.set)(
            tx,
            surface.id,
            0,
            0,
            owner.at_offset(surface.dx, surface.dy),
        );
        (api.alpha)(tx, surface.id, alpha);
    }
}

pub(crate) fn fade_alpha(elapsed: Duration) -> f32 {
    let t = (elapsed.as_secs_f64() / FADE_DURATION.as_secs_f64()).clamp(0.0, 1.0);
    (1.0 - t * t * (3.0 - 2.0 * t)) as f32
}

pub(crate) fn probe_transform() -> Transform {
    Transform {
        a: 2.0,
        d: 2.0,
        tx: -100.0,
        ty: -60.0,
        ..Transform::IDENTITY
    }
}

pub(crate) fn moved_probe_transform() -> Transform {
    Transform {
        tx: -140.0,
        ty: -80.0,
        ..probe_transform()
    }
}

pub(crate) unsafe fn smoke_matches(
    surface: Surface,
    owner: Transform,
    alpha: std::ops::RangeInclusive<f32>,
) -> bool {
    let Some(api) = api() else {
        return false;
    };
    let mut actual = Transform::IDENTITY;
    let mut opacity = -1.0;
    (api.get)(SLSMainConnectionID(), surface.id, &mut actual) == 0
        && (api.get_alpha)(SLSMainConnectionID(), surface.id, &mut opacity) == 0
        && actual == owner.at_offset(surface.dx, surface.dy)
        && alpha.contains(&opacity)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scaled_surfaces_share_owner_space_despite_different_origins() {
        // Inverse transforms map local points to their global presentation.
        // The title's bottom and owner's top must meet at every scale.
        for scale in [1.0, 1.2, 2.0, 5.0] {
            let owner = Transform {
                a: scale,
                d: scale,
                tx: -100.0,
                ty: -60.0,
                ..Transform::IDENTITY
            };
            let title = owner.at_offset(0.0, -22.0);
            let owner_top = (0.0 - owner.ty) / scale;
            let title_bottom = (22.0 - title.ty) / scale;
            assert!((title_bottom - owner_top).abs() < 1e-8);
            let ring = owner.at_offset(-2.0, -24.0);
            let owner_left = -owner.tx / scale;
            let ring_left = -ring.tx / scale;
            assert!((owner_left - ring_left - 2.0 / scale).abs() < 1e-8);
        }
    }
    #[test]
    fn fade_finishes_at_deadline_and_rejects_invalid_transforms() {
        assert_eq!(fade_alpha(Duration::ZERO), 1.0);
        assert_eq!(fade_alpha(FADE_DURATION / 2), 0.5);
        assert_eq!(fade_alpha(FADE_DURATION), 0.0);
        assert_eq!(fade_alpha(FADE_DURATION * 2), 0.0);
        assert!(
            !Transform {
                a: f64::NAN,
                ..Transform::IDENTITY
            }
            .valid()
        );
        assert!(
            !Transform {
                a: 0.0,
                ..Transform::IDENTITY
            }
            .valid()
        );
    }
    #[test]
    fn restoring_normal_presentation_keeps_global_placement() {
        let normal = Transform::normal(Frame {
            x: -500.0,
            y: 200.0,
            width: 600.0,
            height: 400.0,
        });
        assert_eq!(normal.tx, 500.0);
        assert_eq!(normal.ty, -200.0);
        let title = normal.at_offset(0.0, -22.0);
        assert_eq!(title.tx, 500.0);
        assert_eq!(title.ty, -178.0);
    }
}
