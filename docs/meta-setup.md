# Threads & Instagram setup (official Meta API)

The `threads-me` and `instagram-me` recipes read posts through Meta's official APIs. Both only read the account that owns the token:

- **Threads:** your own Threads account.
- **Instagram:** a Business or Creator account that logs in to your app. Switching a personal account to Creator is free in the Instagram app.

Neither API can read other people's accounts.

## 1. Create a Meta Developer account

1. Open https://developers.facebook.com and log in with Facebook.
2. Click **Get Started**, then verify your phone and email.

## 2. Create an app

1. **My Apps → Create App**.
2. Pick the use case:
   - Threads: **Access the Threads API**.
   - Instagram: **Manage messaging & content on Instagram**.
3. Finish the wizard. Development mode is fine: you only read your own account, so no App Review is needed.

## 3. Get a Threads token

1. In the app, go to **Use cases → Access the Threads API → Customize → Settings**. Add your Threads account under **Threads testers**.
2. In the Threads app, go to **Settings → Account → Website permissions → Invites** and accept the invite.
3. Open **Graph API Explorer**:
   - pick your app;
   - switch the host to `graph.threads.com`;
   - add the `threads_basic` scope;
   - click **Generate Threads Access Token**. This token is short-lived (1 hour).
4. Exchange it for a long-lived token (60 days). Run this server-side only, because it carries the app secret:

```bash
curl "https://graph.threads.com/access_token?grant_type=th_exchange_token&client_secret=<APP_SECRET>&access_token=<SHORT_TOKEN>"
```

## 4. Get an Instagram token

1. In the app, go to **Use cases → Instagram → API setup with Instagram login**.
2. Under **Generate access tokens**, add your Instagram Business/Creator account and click **Generate token**. Tokens from the App Dashboard are long-lived (60 days).

## 5. Run

```bash
export EAY_THREADS_TOKEN=...      # never put tokens in recipe files or git
export EAY_INSTAGRAM_TOKEN=...
eay-scraper scrape-provider threads-me
eay-scraper scrape-provider instagram-me
```

## Refresh before day 60

A token can be refreshed once it is at least 24 hours old and not yet expired:

```bash
curl "https://graph.threads.com/refresh_access_token?grant_type=th_refresh_token&access_token=<LONG_TOKEN>"
curl "https://graph.instagram.com/refresh_access_token?grant_type=ig_refresh_token&access_token=<LONG_TOKEN>"
```

If the token expires, the provider job fails with `API error 190` and is retried, then lands in the dead-letter queue (`GET /api/v1/queue/dead`).
