package com.nestwhile.nestread;

import android.app.NativeActivity;
import android.content.Intent;

/**
 * NativeActivity subclass that adds SAF picker launching + result capture.
 * The Rust side launches via the static helpers and polls the static
 * result fields (android-activity has no activity-result channel).
 */
public class BookPickerActivity extends NativeActivity {
    public static volatile boolean done = false;
    public static volatile String resultUri = null;
    public static volatile int resultCode = 0;
    public static final int REQ_OPEN = 4242;
    public static final int REQ_TREE = 4243;

    public static void resetPickerState() {
        done = false;
        resultUri = null;
        resultCode = 0;
    }

    public static void launchOpenDocument(android.app.Activity act) {
        done = false;
        resultUri = null;
        resultCode = 0;
        Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        i.addCategory(Intent.CATEGORY_OPENABLE);
        i.setType("*/*");
        i.putExtra(Intent.EXTRA_MIME_TYPES,
                new String[]{"application/epub+zip", "application/octet-stream"});
        i.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION
                | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
        act.startActivityForResult(i, REQ_OPEN);
    }

    public static void launchOpenTree(android.app.Activity act) {
        done = false;
        resultUri = null;
        resultCode = 0;
        Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
        i.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION
                | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
        act.startActivityForResult(i, REQ_TREE);
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == REQ_OPEN || requestCode == REQ_TREE) {
            String uri = null;
            if (data != null && resultCode == RESULT_OK && data.getData() != null) {
                android.net.Uri u = data.getData();
                uri = u.toString();
                // Keep the grant across process restarts so the last book /
                // library folder can be reopened on the next launch.
                int takeFlags = data.getFlags() & Intent.FLAG_GRANT_READ_URI_PERMISSION;
                if (takeFlags != 0) {
                    try {
                        getContentResolver().takePersistableUriPermission(u, takeFlags);
                    } catch (SecurityException e) {
                        e.printStackTrace();
                    }
                }
            }
            BookPickerActivity.resultCode = resultCode;
            BookPickerActivity.resultUri = uri;
            BookPickerActivity.done = true;
        }
    }
}
