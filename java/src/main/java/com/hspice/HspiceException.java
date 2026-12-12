package com.hspice;

/** A failed call; {@link #status()} is one of the {@code HSPICE_ERR_*} codes. */
public class HspiceException extends RuntimeException {
    private final int status;

    public HspiceException(int status, String message) {
        super(message);
        this.status = status;
    }

    /** Status code from {@link HspiceLibrary}. */
    public int status() {
        return status;
    }

    static void check(int status) {
        if (status != HspiceLibrary.HSPICE_OK) {
            throw new HspiceException(status, HspiceLibrary.INSTANCE.hspice_last_error());
        }
    }
}
