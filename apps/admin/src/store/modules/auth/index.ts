import { computed, reactive, ref } from 'vue';
import { useRoute } from 'vue-router';
import { defineStore } from 'pinia';
import { useLoading } from '@sa/hooks';
import { fetchGetUserInfo, fetchLogin } from '@/service/api';
import { useRouterPush } from '@/hooks/common/router';
import { localStg } from '@/utils/storage';
import { SetupStoreId } from '@/enum';
import { $t } from '@/locales';
import { useRouteStore } from '../route';
import { useTabStore } from '../tab';
import { clearAuthStorage } from './shared';

export const useAuthStore = defineStore(SetupStoreId.Auth, () => {
  const route = useRoute();
  const authStore = useAuthStore();
  const routeStore = useRouteStore();
  const tabStore = useTabStore();
  const { toLogin, redirectFromLogin, routerPush } = useRouterPush(false);
  const { loading: loginLoading, startLoading, endLoading } = useLoading();

  const authenticated = ref(false);
  const sessionChecked = ref(false);
  let sessionProbe: Promise<boolean> | null = null;

  const userInfo: Api.Auth.UserInfo = reactive({
    userId: '',
    userName: '',
    roles: [],
    buttons: []
  });

  /** is super role in static route */
  const isStaticSuper = computed(() => {
    const { VITE_AUTH_ROUTE_MODE, VITE_STATIC_SUPER_ROLE } = import.meta.env;

    return VITE_AUTH_ROUTE_MODE === 'static' && userInfo.roles.includes(VITE_STATIC_SUPER_ROLE);
  });

  /** Is login */
  const isLogin = computed(() => authenticated.value);

  /** Reset auth store */
  async function resetStore() {
    recordUserId();

    clearAuthStorage();

    authStore.$reset();
    authenticated.value = false;
    sessionChecked.value = true;
    sessionProbe = null;

    if (!route.meta.constant) {
      await toLogin();
    }

    tabStore.cacheTabs();
    routeStore.resetStore();
  }

  /** Record the user ID of the previous login session Used to compare with the current user ID on next login */
  function recordUserId() {
    if (!userInfo.userId) {
      return;
    }

    // Store current user ID locally for next login comparison
    localStg.set('lastLoginUserId', userInfo.userId);
  }

  /**
   * Check if current login user is different from previous login user If different, clear all tabs
   *
   * @returns Whether all tabs were cleared
   */
  async function checkTabClear(): Promise<boolean> {
    if (!userInfo.userId) {
      return false;
    }

    const lastLoginUserId = localStg.get('lastLoginUserId');

    // Clear all tabs if current user is different from previous user
    if (!lastLoginUserId || lastLoginUserId !== userInfo.userId) {
      localStg.remove('globalTabs');
      await tabStore.clearTabs();

      localStg.remove('lastLoginUserId');
      return true;
    }

    localStg.remove('lastLoginUserId');
    return false;
  }

  /**
   * Login
   *
   * @param userName User name
   * @param password Password
   * @param [redirect=true] Whether to redirect after login. Default is `true`
   */
  async function login(userName: string, password: string, redirect = true) {
    // Preserve the authorization request before authentication or tab cleanup can navigate away.
    const requestedRedirect = route.query.redirect;
    const oauthRedirect =
      typeof requestedRedirect === 'string' && /^\/oauth-consent(?:\?|$)/.test(requestedRedirect)
        ? requestedRedirect
        : undefined;
    startLoading();

    const { error } = await fetchLogin(userName, password);

    if (!error) {
      const pass = await establishSession();

      if (pass) {
        // Check if the tab needs to be cleared
        const isClear = await checkTabClear();
        let needRedirect = redirect;

        if (isClear) {
          // Ordinary page redirects from the previous session should not survive an account change.
          needRedirect = false;
        }
        if (redirect && oauthRedirect) {
          await routerPush(oauthRedirect);
        } else {
          await redirectFromLogin(needRedirect);
        }

        window.$notification?.success({
          title: $t('page.login.common.loginSuccess'),
          content: $t('page.login.common.welcomeBack', { userName: userInfo.userName }),
          duration: 4500
        });
      }
    } else {
      resetStore();
    }

    endLoading();
  }

  async function establishSession() {
    // Purge any legacy localStorage credentials; authentication now rides exclusively on HttpOnly cookies.
    clearAuthStorage();

    const pass = await getUserInfo();

    authenticated.value = pass;
    sessionChecked.value = true;
    return pass;
  }

  async function getUserInfo() {
    const { data: info, error } = await fetchGetUserInfo();

    if (!error) {
      // update store
      Object.assign(userInfo, info);

      return true;
    }

    return false;
  }

  async function initUserInfo() {
    clearAuthStorage();
    const pass = await getUserInfo();
    authenticated.value = pass;
    sessionChecked.value = true;
    if (!pass) {
      userInfo.userId = '';
      userInfo.userName = '';
      userInfo.roles = [];
      userInfo.buttons = [];
    }
    return pass;
  }

  async function ensureSession() {
    if (sessionChecked.value) {
      return authenticated.value;
    }
    if (!sessionProbe) {
      sessionProbe = initUserInfo().finally(() => {
        sessionProbe = null;
      });
    }
    return sessionProbe;
  }

  return {
    userInfo,
    isStaticSuper,
    isLogin,
    loginLoading,
    resetStore,
    login,
    initUserInfo,
    ensureSession
  };
});
