import { openPixViewer } from '../../navigation/openPixViewer';

const BOB = '22222222-2222-4222-8222-222222222222';

describe('openPixViewer', () => {
  it('opens the pix oldest first, or nothing when there are none', () => {
    const navigate = jest.fn();
    openPixViewer({ navigate } as any, { userId: BOB, username: 'bob' }, []);
    expect(navigate).not.toHaveBeenCalled();
    openPixViewer({ navigate } as any, { userId: BOB, username: 'bob' }, [
      { id: 'p2', sentAt: 200 },
      { id: 'p1', sentAt: 100 },
    ]);
    expect(navigate).toHaveBeenCalledWith('MediaViewer', {
      mode: 'pix',
      userId: BOB,
      username: 'bob',
      entryIds: ['p1', 'p2'],
    });
  });
});
