import { refreshMessages, refreshProfiles, refreshStories } from '../refresh';
import { resetSession, useStore } from '../store';
import { signInAs } from './support';
import { getFakeBridge } from '../../native/__fixtures__/reactNativeMock';

const bridge = getFakeBridge();

const BOB = '22222222-2222-4222-8222-222222222222';

beforeEach(resetSession);

describe('slice refresh & coalescing', () => {
  it('refreshes messages, stories, and profiles from the bridge', async () => {
    bridge.__deliverMessage({ id: 'dm_1', peerUserId: BOB, authorUserId: BOB, content: 'hello' });
    bridge.__deliverStory({ id: 's_1', authorUserId: BOB, content: 'my day' });
    bridge.__deliverProfile({ userId: BOB, displayName: 'Bob', bio: 'hi' });

    await Promise.all([refreshMessages(), refreshStories(), refreshProfiles()]);

    expect(useStore.getState().messages.map(m => m.id)).toEqual(['dm_1']);
    expect(useStore.getState().stories.map(s => s.id)).toEqual(['s_1']);
    expect(useStore.getState().profiles.map(p => p.userId)).toEqual([BOB]);
  });

  it('coalesces concurrent refreshMessages calls so in-flight arrivals are not lost', async () => {
    signInAs();
    const firstRefresh = refreshMessages();
    bridge.__deliverMessage({
      id: 'dm_race',
      peerUserId: BOB,
      authorUserId: BOB,
      content: 'arrived during refresh',
    });
    await Promise.all([firstRefresh, refreshMessages()]);

    expect(useStore.getState().messages.map(m => m.id)).toEqual(['dm_race']);
  });

  it('coalesces concurrent refreshStories and refreshProfiles calls into at most one in-flight + one trailing pass', async () => {
    bridge.__calls.length = 0;

    await Promise.all([refreshStories(), refreshStories(), refreshStories()]);
    expect(bridge.__calls.filter(c => c === 'getStories')).toHaveLength(2);

    bridge.__calls.length = 0;
    await Promise.all([refreshProfiles(), refreshProfiles(), refreshProfiles()]);
    expect(bridge.__calls.filter(c => c === 'getProfiles')).toHaveLength(2);
  });

  it('swallows failures rather than rejecting', async () => {
    signInAs();
    bridge.__failNext('getConversationItems', 'STORAGE_ERROR');
    bridge.__failNext('getStories', 'STORAGE_ERROR');
    bridge.__failNext('getProfiles', 'STORAGE_ERROR');

    await expect(
      Promise.all([refreshMessages(), refreshStories(), refreshProfiles()]),
    ).resolves.toBeDefined();
  });
});
