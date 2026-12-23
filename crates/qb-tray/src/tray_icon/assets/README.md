# quota-baton artwork

Use `master-light.svg` on light backgrounds and `master-dark.svg` on dark ones for large artwork. At small sizes the gap between the lanes disappears if the master is scaled down. Choose the corresponding `icon-{16,20,24,32}-{light,dark}.svg` by physical pixel size. The two lanes, their spacing and the orange baton are drawn separately for each size.

The settings page displays the 32px SVG. The Windows notification area, dashboard window, flyout header and executable resources share the native frames in this directory. Each frame is a top-down array of premultiplied BGRA pixels with no header. The status badge is added at runtime.

The 40px frame is for the flyout header at 200% scaling. It is rendered directly from the 32px vector. The four shell sizes are unchanged.

After editing a small SVG, regenerate and check the native frames from this directory with Python and PyMuPDF 1.25.4.

```sh
python -I render.py
python -I render.py --check
```

Commit the updated SVG and its frame together. Cargo builds and the application require neither Python nor an SVG library.
