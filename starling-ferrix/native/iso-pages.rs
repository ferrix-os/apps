    mod optical {
        use super::Result;
        static WINDOW: ferrix_sync::Once<u64> = ferrix_sync::Once::new();
        pub(super) fn probe(pages:u64)->Result<()> {
            if pages==0 || pages>16384 {return Err("page extent");}
            let base=crate::vmap::image_window().map_err(|_|"page window")?;
            let _ = WINDOW.call_once(||base);
            Ok(())
        }
        pub(super) fn page(i:u64,out:&mut [u8])->Result<()> {
            if i>=16384 || out.len()!=4096 {return Err("page bounds");}
            let base=*WINDOW.get().ok_or("page mapping")?;
            // SAFETY: Permanent kernel-only RO/NX 64 MiB image, one bounded
            // page copied to a fresh frame, verified before publication.
            out.copy_from_slice(unsafe{core::slice::from_raw_parts((base+i*4096) as *const u8,4096)});
            Ok(())
        }
    }
}
