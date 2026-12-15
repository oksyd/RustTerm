//! Linux libfido2 ABI. Handles stay on a single blocking thread and never
//! cross into the application event loop or the wire protocol.
use std::ffi::{c_char, c_void};
pub(super) type Handle = *mut c_void;
type View = *const c_void;
type StringPtr = *const c_char;

macro_rules! symbols{
    ($($name:ident($($arg:ty),*) $(->$out:ty)?;)+)=>{
        pub(super) struct Api{
            $(pub(super) $name:unsafe extern "C" fn($($arg),*) $(->$out)?,)+
            _library:libloading::Library,
        }
        impl Api{
            pub(super) fn load()->Option<Self>{
                // SAFETY: signatures follow fido.h and fido/credman.h. All symbols
                // are required and their library is held as long as they are live.
                unsafe{
                    let library=libloading::Library::new("libfido2.so.1").ok()?;
                    Some(Self{
                        $($name:*library.get::<unsafe extern "C" fn($($arg),*) $(->$out)?>(concat!(stringify!($name),"\0").as_bytes()).ok()?,)+
                        _library:library,
                    })
                }
            }
        }
    }
}

symbols! {
    fido_init(i32);
    fido_dev_info_new(usize)->Handle;
    fido_dev_info_manifest(Handle,usize,*mut usize)->i32;
    fido_dev_info_ptr(View,usize)->View;
    fido_dev_info_free(*mut Handle,usize);
    fido_dev_info_path(View)->StringPtr;
    fido_dev_new()->Handle;
    fido_dev_free(*mut Handle);
    fido_dev_set_timeout(Handle,i32)->i32;
    fido_dev_open(Handle,StringPtr)->i32;
    fido_dev_close(Handle)->i32;
    fido_dev_has_uv(View)->bool;
    fido_dev_has_pin(View)->bool;
    fido_dev_supports_credman(View)->bool;
    fido_dev_get_assert(Handle,Handle,StringPtr)->i32;
    fido_dev_make_cred(Handle,Handle,StringPtr)->i32;
    fido_assert_new()->Handle;
    fido_assert_free(*mut Handle);
    fido_assert_set_rp(Handle,StringPtr)->i32;
    fido_assert_set_clientdata_hash(Handle,*const u8,usize)->i32;
    fido_assert_set_uv(Handle,i32)->i32;
    fido_assert_set_up(Handle,i32)->i32;
    fido_assert_allow_cred(Handle,*const u8,usize)->i32;
    fido_assert_count(View)->usize;
    fido_assert_authdata_raw_ptr(View,usize)->*const u8;
    fido_assert_authdata_raw_len(View,usize)->usize;
    fido_assert_id_ptr(View,usize)->*const u8;
    fido_assert_id_len(View,usize)->usize;
    fido_assert_sig_ptr(View,usize)->*const u8;
    fido_assert_sig_len(View,usize)->usize;
    fido_assert_user_id_ptr(View,usize)->*const u8;
    fido_assert_user_id_len(View,usize)->usize;
    fido_cred_new()->Handle;
    fido_cred_free(*mut Handle);
    fido_cred_set_type(Handle,i32)->i32;
    fido_cred_set_clientdata_hash(Handle,*const u8,usize)->i32;
    fido_cred_set_rp(Handle,StringPtr,StringPtr)->i32;
    fido_cred_set_user(Handle,*const u8,usize,StringPtr,StringPtr,StringPtr)->i32;
    fido_cred_set_rk(Handle,i32)->i32;
    fido_cred_set_uv(Handle,i32)->i32;
    fido_cred_exclude(Handle,*const u8,usize)->i32;
    fido_cred_authdata_raw_ptr(View)->*const u8;
    fido_cred_authdata_raw_len(View)->usize;
    fido_cred_id_ptr(View)->*const u8;
    fido_cred_id_len(View)->usize;
    fido_cred_user_id_ptr(View)->*const u8;
    fido_cred_user_id_len(View)->usize;
    fido_cred_user_name(View)->StringPtr;
    fido_cred_display_name(View)->StringPtr;
    fido_cred_flags(View)->u8;
    fido_credman_rk_new()->Handle;
    fido_credman_rk_free(*mut Handle);
    fido_credman_rk_count(View)->usize;
    fido_credman_rk(View,usize)->View;
    fido_credman_get_dev_rk(Handle,StringPtr,Handle,StringPtr)->i32;
}
