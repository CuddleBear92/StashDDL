# The Argonaut showcase

This static site is separate from the desktop client. It uses the same curated demo screenshot files as the main README and doesn't fetch images or release data from visitors' browsers.

## Enable GitHub Pages

1. Merge the showcase changes to `main`. The testing branch does not publish the public site.
2. In the repository, select **Settings → Pages → Build and deployment → Source → GitHub Actions**.
3. In **Actions → Publish showcase**, run the workflow on `main`. Its deployment job reports the public URL. Use the default `github-pages` environment and allow deployments from the default branch.

Future site changes on `main` and completed desktop builds on the stable/testing branches refresh the same site. A twice-daily check also covers changes made directly on the Releases page. The completed-build trigger matters because releases published using the desktop workflow's `GITHUB_TOKEN` don't start a normal release-event workflow. Build and publish preview content only from `main`; a testing build never gets to install a different site source.

## Local preview

From the repository root:

```sh
python3 docs/site/build.py --output /tmp/stashddl-showcase
python3 -m http.server --directory /tmp/stashddl-showcase 8000
```

To preview release cards, pass JSON from the GitHub release and release-list endpoints via `--stable` and `--releases`. The site only links packages that exist in the published release; platforms that are still building remain available from the changelog once published. Release cards are independent: a testing build cannot fill the stable card.

Screenshots are read from the README's `docs/screenshots` folder once the refreshed `home.png` is present. Keep every included image public-safe: blur all artwork, thumbnails and avatars from online sources, and show no account details or personal paths.
