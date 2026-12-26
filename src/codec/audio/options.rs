//! Codec options that must not fail silently

use std::ffi::CStr;
use std::os::raw::c_void;

use crate::codec::{CodecContext, CodecError, CodecResult};
use crate::ffi::{
  self,
  avutil::{av_opt_find, av_opt_set, av_opt_set_double, av_opt_set_int, opt_flag},
};

/// Value of a codec option
#[derive(Debug, Clone, Copy)]
pub enum OptionValue {
  Int(i64),
  Float(f64),
  Text(&'static CStr),
}

/// Does this build's codec know the option?
pub fn has_option(context: &mut CodecContext, name: &CStr) -> bool {
  let option = unsafe {
    av_opt_find(
      context.as_mut_ptr() as *mut c_void,
      name.as_ptr(),
      std::ptr::null(),
      0,
      opt_flag::SEARCH_CHILDREN,
    )
  };
  !option.is_null()
}

/// Set an option of the context or of its codec, before the codec opens unless
/// the option can change later. An option the codec lacks or a value it rejects is
/// an error.
pub fn set_option(context: &mut CodecContext, name: &CStr, value: OptionValue) -> CodecResult<()> {
  let object = context.as_mut_ptr() as *mut c_void;
  let result = unsafe {
    match value {
      OptionValue::Int(value) => {
        av_opt_set_int(object, name.as_ptr(), value, opt_flag::SEARCH_CHILDREN)
      }
      OptionValue::Float(value) => {
        av_opt_set_double(object, name.as_ptr(), value, opt_flag::SEARCH_CHILDREN)
      }
      OptionValue::Text(value) => av_opt_set(
        object,
        name.as_ptr(),
        value.as_ptr(),
        opt_flag::SEARCH_CHILDREN,
      ),
    }
  };
  if result < 0 {
    return Err(CodecError::InvalidConfig(format!(
      "option {}={:?} rejected: {}",
      name.to_string_lossy(),
      value,
      ffi::FFmpegError::from_code(result)
    )));
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn unknown_options_and_bad_values_are_errors() {
    let mut context = CodecContext::new_encoder_by_name("libopus").unwrap();
    assert!(has_option(&mut context, c"frame_duration"));
    assert!(!has_option(&mut context, c"no_such_option"));
    assert!(set_option(&mut context, c"no_such_option", OptionValue::Int(1)).is_err());
    assert!(set_option(&mut context, c"packet_loss", OptionValue::Int(101)).is_err());
    assert!(set_option(&mut context, c"packet_loss", OptionValue::Int(100)).is_ok());
    assert!(set_option(&mut context, c"application", OptionValue::Text(c"voip")).is_ok());
  }
}
